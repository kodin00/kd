//! Delegated work: the tools an orchestrator sees, and the workers behind them.

use std::{
    path::PathBuf,
    sync::{Arc, PoisonError, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{LaneHost, Shared, lock, prompts};
use crate::{
    config::{Isolation, LEAD, Mode, Role, canonical_role},
    event::{AgentEvent, Decision, EngineEvent, LaneStatus, MANDOR, PermissionRequest, ToolKind},
    git::Patch,
    mcp::server::{Tool, Tools},
    process::Cancel,
    provider::{self, Host, policy},
    session::shorten,
    skills,
};

/// Below the tool timeout of every harness kd knows. The orchestrator simply waits again.
const MAX_WAIT: u64 = 50;

/// One delegated task.
pub struct Task {
    id: String,
    role: String,
    title: String,
    status: LaneStatus,
    /// Holds one of the parallel slots.
    started: bool,
    report: String,
    patch: Option<Patch>,
    branch: Option<String>,
    images: Vec<PathBuf>,
    applied: bool,
    /// The orchestrator has seen the result.
    delivered: bool,
    cancel: Cancel,
}

impl Task {
    fn finished(&self) -> bool {
        self.status != LaneStatus::Running
    }

    pub(super) fn view(&self) -> Value {
        let mut view = json!({
            "task_id": self.id,
            "role": self.role,
            "title": self.title,
            "status": match self.status {
                LaneStatus::Running if !self.started => json!("queued"),
                status => json!(status),
            },
        });
        if self.finished() {
            view["report"] = json!(self.report);
        }
        if let Some(patch) = &self.patch {
            view["changes"] = json!(patch.stat);
            if let Some(branch) = &self.branch {
                view["branch"] = json!(branch);
            }
            view["applied"] = json!(self.applied);
            if !self.applied {
                view["next"] = json!(
                    "These changes are NOT in the project yet. Call task_apply to bring them in."
                );
            }
        }
        if !self.images.is_empty() {
            view["images"] = json!(self.images);
        }
        view
    }
}

/// The MCP tools. Crew members only get the skill tools, so delegation never nests.
pub struct KdTools {
    pub(super) shared: Arc<Shared>,
    pub(super) lead: bool,
}

impl Tools for KdTools {
    fn list(&self) -> Vec<Tool> {
        let text = |about: &str| json!({"type": "string", "description": about});
        let object = |properties: Value, required: &[&str]| json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
        let task = || {
            object(
                json!({"task_id": text("From delegate_task.")}),
                &["task_id"],
            )
        };
        let mut tools = vec![
            Tool {
                name: "list_skills",
                description: "List the skills installed on this machine.",
                schema: object(json!({}), &[]),
                read_only: true,
            },
            Tool {
                name: "use_skill",
                description: "Load a skill's full instructions. Follow them for the current task.",
                schema: object(json!({"name": text("Exact skill name.")}), &["name"]),
                read_only: true,
            },
        ];
        if self.lead {
            tools.extend([
                Tool { name: "crew", description: "List crew members: provider, model, strengths, and whether they are available.", schema: object(json!({}), &[]), read_only: true },
                Tool {
                    name: "delegate_task",
                    description: "Give one crew member one task. Returns a task_id at once; the work runs in the background. Start independent tasks together. The member sees only `task`. No secrets in it.",
                    schema: object(
                        json!({
                            "role": text("Crew member, e.g. tukang."),
                            "title": text("A few words for the user's crew board."),
                            "task": text("Complete brief: goal, files, constraints, how to verify."),
                        }),
                        &["role", "title", "task"],
                    ),
                    read_only: false,
                },
                Tool {
                    name: "task_wait",
                    description: "Wait until a running task finishes, then return its report. Also returns the state of the others. Call it again while tasks are still running.",
                    schema: object(
                        json!({
                            "task_ids": {"type": "array", "items": {"type": "string"}, "description": "Only these tasks. Default: all."},
                            "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": MAX_WAIT},
                        }),
                        &[],
                    ),
                    read_only: true,
                },
                Tool { name: "task_apply", description: "Bring a finished task's changes into the project as uncommitted edits. All or nothing.", schema: task(), read_only: false },
                Tool { name: "task_cancel", description: "Stop a task you no longer need.", schema: task(), read_only: false },
            ]);
        }
        tools
    }

    fn call(&self, name: &str, arguments: &Value) -> Result<String> {
        let text = |key: &str| {
            arguments[key]
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .with_context(|| format!("`{key}` is required"))
        };
        match name {
            "list_skills" => Ok(skills::index(&self.shared.skills)),
            "use_skill" => {
                let wanted = text("name")?;
                skills::load(
                    skills::find(&self.shared.skills, wanted)
                        .with_context(|| format!("no skill `{wanted}`, see list_skills"))?,
                )
            }
            "crew" if self.lead => Ok(self.crew()),
            "delegate_task" if self.lead => {
                delegate(&self.shared, text("role")?, text("title")?, text("task")?)
            }
            "task_wait" if self.lead => {
                let ids: Vec<&str> = arguments["task_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let seconds = arguments["timeout_seconds"]
                    .as_u64()
                    .unwrap_or(MAX_WAIT)
                    .clamp(1, MAX_WAIT);
                wait(&self.shared, &ids, Duration::from_secs(seconds))
            }
            "task_apply" if self.lead => apply(&self.shared, text("task_id")?),
            "task_cancel" if self.lead => {
                let id = text("task_id")?;
                with_task(&self.shared, id, |task| task.cancel.cancel())?;
                self.shared.changed.notify_all();
                Ok(format!("{id} is stopping"))
            }
            other => bail!("no tool `{other}`"),
        }
    }
}

impl KdTools {
    fn crew(&self) -> String {
        let config = lock(&self.shared.config).clone();
        let members: Vec<_> = config
            .crew
            .iter()
            .filter(|(name, _)| name.as_str() != LEAD)
            .map(|(name, role)| {
                let found = provider::locate(role.provider, &config.provider(role.provider), &self.shared.paths, &self.shared.path);
                json!({
                    "role": name,
                    "provider": role.provider,
                    "model": role.model.as_deref().unwrap_or("provider default"),
                    "about": role.about,
                    "isolated": role.isolation == Isolation::Worktree && self.shared.repo.is_some(),
                    "available": found.map_or_else(|error| json!(error.to_string()), |_| json!(true)),
                })
            })
            .collect();
        json!(members).to_string()
    }
}

fn with_task<T>(shared: &Shared, id: &str, act: impl FnOnce(&mut Task) -> T) -> Result<T> {
    let mut tasks = lock(&shared.tasks);
    let task = tasks
        .iter_mut()
        .find(|task| task.id == id)
        .with_context(|| format!("no task `{id}` in this session"))?;
    Ok(act(task))
}

fn delegate(shared: &Arc<Shared>, role: &str, title: &str, brief: &str) -> Result<String> {
    let name = canonical_role(role);
    let config = lock(&shared.config).clone();
    let member = config
        .crew
        .get(&name)
        .filter(|_| name != LEAD)
        .with_context(|| {
            let names: Vec<_> = config
                .crew
                .keys()
                .filter(|key| *key != LEAD)
                .map(String::as_str)
                .collect();
            format!("no crew member `{role}`. Pick one of: {}", names.join(", "))
        })?;
    // Fail now rather than in the background when the CLI is missing.
    provider::locate(
        member.provider,
        &config.provider(member.provider),
        &shared.paths,
        &shared.path,
    )?;
    let cancel = lock(&shared.cancel).child();
    if cancel.is_cancelled() {
        bail!("the user stopped this turn");
    }
    let lane = shared.next_lane.fetch_add(1, Ordering::SeqCst);
    let id = format!("t{lane}");
    let title = shorten(title, 80);
    lock(&shared.tasks).push(Task {
        id: id.clone(),
        role: name.clone(),
        title: title.clone(),
        status: LaneStatus::Running,
        started: false,
        report: String::new(),
        patch: None,
        branch: None,
        images: Vec::new(),
        applied: false,
        delivered: false,
        cancel: cancel.clone(),
    });
    shared.emit(EngineEvent::LaneOpened {
        lane,
        role: name.clone(),
        provider: member.provider,
        model: member.model.clone(),
        title,
    });
    let worker = Worker {
        host: LaneHost {
            shared: Arc::clone(shared),
            lane,
            cancel,
        },
        id: id.clone(),
        name,
        role: member.clone(),
        brief: brief.to_string(),
    };
    thread::spawn(move || worker.run());
    Ok(json!({"task_id": id, "status": "running", "next": "Start other independent tasks, then call task_wait."}).to_string())
}

struct Worker {
    host: LaneHost,
    id: String,
    name: String,
    role: Role,
    brief: String,
}

#[derive(Default)]
struct Outcome {
    report: String,
    cancelled: bool,
    patch: Option<Patch>,
    branch: Option<String>,
    images: Vec<PathBuf>,
}

/// Frees a parallel slot, also when the worker panics.
struct Slot<'a>(&'a Worker);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let shared = &self.0.host.shared;
        // Only still running when the worker never got to report.
        if let Ok(true) = with_task(shared, &self.0.id, |task| !task.finished()) {
            self.0.close(
                LaneStatus::Failed,
                Outcome {
                    report: "The worker crashed.".into(),
                    ..Outcome::default()
                },
            );
        }
        shared.changed.notify_all();
    }
}

impl Worker {
    fn run(self) {
        let _slot = Slot(&self);
        let result = if self.take_slot() {
            self.work()
        } else {
            Ok(Outcome {
                cancelled: true,
                ..Outcome::default()
            })
        };
        let cancelled = self.host.cancelled();
        match result {
            Ok(outcome) if outcome.cancelled || cancelled => {
                self.close(LaneStatus::Cancelled, outcome)
            }
            Ok(outcome) => self.close(LaneStatus::Done, outcome),
            Err(_) if cancelled => self.close(LaneStatus::Cancelled, Outcome::default()),
            Err(error) => self.close(
                LaneStatus::Failed,
                Outcome {
                    report: format!("{error:#}"),
                    ..Outcome::default()
                },
            ),
        }
    }

    /// Waits for a free place. False when cancelled first.
    fn take_slot(&self) -> bool {
        let shared = &self.host.shared;
        let limit = lock(&shared.config).max_parallel;
        let mut tasks = lock(&shared.tasks);
        loop {
            if self.host.cancelled() {
                return false;
            }
            if tasks
                .iter()
                .filter(|task| task.started && !task.finished())
                .count()
                < limit
            {
                if let Some(task) = tasks.iter_mut().find(|task| task.id == self.id) {
                    task.started = true;
                }
                return true;
            }
            tasks = shared
                .changed
                .wait_timeout(tasks, Duration::from_millis(200))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn work(&self) -> Result<Outcome> {
        let shared = &self.host.shared;
        let mode = shared.mode();
        let session = lock(&shared.session).id.clone();
        let repo = shared
            .repo
            .as_ref()
            .filter(|_| self.role.isolation == Isolation::Worktree && mode != Mode::Plan);
        let Some(repo) = repo else {
            return self.ask_agent(shared.paths.project.clone(), false, mode);
        };
        let path = shared
            .paths
            .data
            .join("worktrees")
            .join(&session)
            .join(&self.id);
        let (base, tree) = {
            let _guard = lock(&shared.git);
            let base = repo.snapshot(&format!("refs/kd/{session}/{}-base", self.id))?;
            (base.clone(), repo.add_worktree(&path, &base)?)
        };
        // Edits stay in the worktree until `task_apply` brings them in, and that one asks.
        let inside = if mode == Mode::Ask { Mode::Edits } else { mode };
        let result = self.ask_agent(tree.workdir(), true, inside);
        let _guard = lock(&shared.git);
        // Partial work is kept too: the branch outlives a failed or cancelled worker.
        let branch = format!("kd/{session}/{}", self.id);
        let tip = tree.snapshot(&format!("refs/heads/{branch}"));
        let removed = repo.remove_worktree(&path);
        let patch = repo.compare(&base, &tip?)?;
        if patch.is_none() {
            repo.delete_ref(&format!("refs/heads/{branch}"))?;
        }
        removed?;
        let mut outcome = result.map_err(|error| match &patch {
            Some(_) => error.context(format!("partial work is on branch `{branch}`")),
            None => error,
        })?;
        outcome.branch = patch.is_some().then_some(branch);
        outcome.patch = patch;
        Ok(outcome)
    }

    fn ask_agent(&self, cwd: PathBuf, isolated: bool, mode: Mode) -> Result<Outcome> {
        let shared = &self.host.shared;
        let instructions = prompts::worker(&self.name, &self.role, &shared.skills, isolated);
        let mut agent = provider::connect(shared.launch(&self.role, cwd, instructions, false)?);
        let reply = agent.turn(&self.brief, mode, &self.host)?;
        let images = shared.keep_images(&reply.images, &self.id);
        for path in &images {
            self.host.emit(AgentEvent::Image { path: path.clone() });
        }
        Ok(Outcome {
            report: reply.text,
            cancelled: reply.cancelled,
            images,
            ..Outcome::default()
        })
    }

    fn close(&self, status: LaneStatus, outcome: Outcome) {
        let shared = &self.host.shared;
        let mut summary = shorten(&outcome.report, 400);
        if let Some(patch) = &outcome.patch {
            summary = format!("{summary}\n{}", patch.stat);
        }
        // Missing only after /new cleared the board.
        let _ = with_task(shared, &self.id, |task| {
            task.status = status;
            task.report = outcome.report;
            task.patch = outcome.patch;
            task.branch = outcome.branch;
            task.images = outcome.images;
        });
        shared.emit(EngineEvent::LaneClosed {
            lane: self.host.lane,
            status,
            summary: summary.trim().to_string(),
        });
        shared.changed.notify_all();
    }
}

/// Returns as soon as there is a result nobody has read yet.
fn wait(shared: &Shared, ids: &[&str], timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    let mut tasks = lock(&shared.tasks);
    for id in ids {
        if !tasks.iter().any(|task| task.id == *id) {
            bail!("no task `{id}` in this session");
        }
    }
    loop {
        let wanted = |task: &&mut Task| {
            if ids.is_empty() {
                !task.delivered
            } else {
                ids.contains(&task.id.as_str())
            }
        };
        let running = tasks.iter_mut().filter(wanted).any(|task| !task.finished());
        let news = tasks
            .iter_mut()
            .filter(wanted)
            .any(|task| task.finished() && !task.delivered);
        let left = deadline.saturating_duration_since(Instant::now());
        if news || !running || left.is_zero() {
            let views: Vec<_> = tasks
                .iter_mut()
                .filter(wanted)
                .map(|task| {
                    task.delivered = task.finished();
                    task.view()
                })
                .collect();
            return Ok(json!({"tasks": views, "still_running": running}).to_string());
        }
        tasks = shared
            .changed
            .wait_timeout(tasks, left.min(Duration::from_millis(500)))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn apply(shared: &Arc<Shared>, id: &str) -> Result<String> {
    let repo = shared
        .repo
        .as_ref()
        .context("this is not a git repository")?;
    let (patch, branch, applied) = with_task(shared, id, |task| {
        (task.patch.clone(), task.branch.clone(), task.applied)
    })?;
    let patch = patch.with_context(|| format!("{id} has no changes to apply. Is it finished?"))?;
    if applied {
        bail!("{id} is already applied");
    }
    let mode = shared.mode();
    let allowed = match policy::decide(mode, ToolKind::Edit, &patch.files, &repo.top) {
        Some(decision) => decision,
        None => {
            let cancel = lock(&shared.cancel).clone();
            LaneHost {
                shared: Arc::clone(shared),
                lane: MANDOR,
                cancel,
            }
            .ask(PermissionRequest {
                title: format!("Apply the changes of {id}"),
                detail: patch
                    .files
                    .iter()
                    .map(|file| repo.top.join(file).display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
                kind: ToolKind::Edit,
            })
        }
    };
    if allowed == Decision::Deny {
        bail!(
            "not allowed: {}",
            if mode == Mode::Plan {
                "kd is in plan mode"
            } else {
                "the user declined"
            }
        );
    }
    let _guard = lock(&shared.git);
    repo.apply(&patch).with_context(|| {
        format!("nothing was changed, because the patch no longer fits. The work is on branch `{}`; bring it in by hand", branch.as_deref().unwrap_or_default())
    })?;
    if let Some(branch) = &branch {
        let _ = repo.delete_ref(&format!("refs/heads/{branch}"));
    }
    with_task(shared, id, |task| {
        task.applied = true;
        task.branch = None;
    })?;
    Ok(format!(
        "Applied {} file(s) as uncommitted edits:\n{}",
        patch.files.len(),
        patch.stat
    ))
}

/// Waits for the crew after the orchestrator stopped talking. Returns the results it has not read,
/// or `None` when there are none.
pub fn collect(shared: &Shared, cancel: &Cancel) -> Option<String> {
    let mut tasks = lock(&shared.tasks);
    while tasks.iter().any(|task| !task.finished()) {
        if cancel.is_cancelled() {
            return None;
        }
        tasks = shared
            .changed
            .wait_timeout(tasks, Duration::from_millis(100))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    let views: Vec<_> = tasks
        .iter_mut()
        .filter(|task| !task.delivered)
        .map(|task| {
            task.delivered = true;
            task.view()
        })
        .collect();
    (!views.is_empty()).then(|| {
        format!(
            "[kd] The tasks you delegated have finished. Continue with these results:\n{}",
            json!(views)
        )
    })
}

/// Stops every worker and waits until the last one is gone.
pub fn settle(shared: &Shared) {
    let mut tasks = lock(&shared.tasks);
    for task in tasks.iter() {
        task.cancel.cancel();
    }
    while tasks.iter().any(|task| !task.finished()) {
        tasks = shared
            .changed
            .wait_timeout(tasks, Duration::from_millis(100))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}
