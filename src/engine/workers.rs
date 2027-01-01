//! Delegated work: the tools the user's model has for it, and the workers behind them.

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
    config::{Mode, ProviderId},
    event::{AgentEvent, EngineEvent, LaneStatus},
    git::Patch,
    mcp::server::{Tool, Tools},
    process::Cancel,
    provider::{self, Host},
    session::{Choice, shorten},
    skills,
};

/// Below the tool timeout of every harness kd knows. The model simply waits again.
const MAX_WAIT: u64 = 50;

/// One delegated task.
pub struct Task {
    id: String,
    /// Full name of the model that does it.
    model: String,
    title: String,
    status: LaneStatus,
    /// Holds one of the parallel slots.
    started: bool,
    report: String,
    patch: Option<Patch>,
    branch: Option<String>,
    images: Vec<PathBuf>,
    applied: bool,
    /// The model that delegated it has seen the result.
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
            "model": self.model,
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

/// The MCP tools. Workers only get the skill tools, so delegation never nests.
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
                Tool { name: "list_models", description: "List the models that can take a task, from every provider the user is signed in to.", schema: object(json!({}), &[]), read_only: true },
                Tool {
                    name: "delegate_task",
                    description: "Give one task to another model. Only when the user asked you to delegate or to involve that model. Returns a task_id at once; the work runs in the background. Start independent tasks together. The model sees only `task`. No secrets in it.",
                    schema: object(
                        json!({
                            "model": text("The model the user named, or `provider:id[/effort]` from list_models."),
                            "title": text("A few words that tell the user what it does."),
                            "task": text("Complete brief: goal, files, constraints, how to verify."),
                        }),
                        &["model", "title", "task"],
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
            "list_models" if self.lead => Ok(list_models(&self.shared)),
            "delegate_task" if self.lead => {
                delegate(&self.shared, text("model")?, text("title")?, text("task")?)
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

fn list_models(shared: &Shared) -> String {
    let providers: Vec<_> = shared
        .offers(&ProviderId::ALL)
        .into_iter()
        .map(|(id, models)| match models {
            Ok(models) => {
                let models: Vec<_> = models
                    .iter()
                    .map(|model| {
                        json!({
                            "model": format!("{id}:{}", model.id),
                            "name": model.name,
                            "about": model.about,
                            "efforts": model.efforts,
                        })
                    })
                    .collect();
                json!({"provider": id, "models": models})
            }
            Err(problem) => json!({"provider": id, "not_available": problem}),
        })
        .collect();
    json!(providers).to_string()
}

fn with_task<T>(shared: &Shared, id: &str, act: impl FnOnce(&mut Task) -> T) -> Result<T> {
    let mut tasks = lock(&shared.tasks);
    let task = tasks
        .iter_mut()
        .find(|task| task.id == id)
        .with_context(|| format!("no task `{id}` in this session"))?;
    Ok(act(task))
}

fn delegate(shared: &Arc<Shared>, model: &str, title: &str, brief: &str) -> Result<String> {
    let choice = shared.resolve(model)?;
    let cancel = lock(&shared.cancel).child();
    if cancel.is_cancelled() {
        bail!("the user stopped this turn");
    }
    let lane = shared.next_lane.fetch_add(1, Ordering::SeqCst);
    let id = format!("t{lane}");
    let title = shorten(title, 80);
    lock(&shared.tasks).push(Task {
        id: id.clone(),
        model: choice.model.name.clone(),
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
        name: choice.model.name.clone(),
        provider: choice.model.provider,
        model: Some(choice.model.id.clone()),
        title,
    });
    let worker = Worker {
        host: LaneHost {
            shared: Arc::clone(shared),
            lane,
            cancel,
        },
        id: id.clone(),
        choice: choice.clone(),
        brief: brief.to_string(),
    };
    thread::spawn(move || worker.run());
    Ok(json!({"task_id": id, "model": choice.model.name, "status": "running", "next": "Start other independent tasks, then call task_wait."}).to_string())
}

struct Worker {
    host: LaneHost,
    id: String,
    choice: Choice,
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
        let session = lock(&shared.session).id.clone();
        let Some(repo) = &shared.repo else {
            return self.ask_agent(shared.paths.project.clone(), false);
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
        // Edits stay in the worktree until `task_apply` brings them in.
        let result = self.ask_agent(tree.workdir(), true);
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

    fn ask_agent(&self, cwd: PathBuf, isolated: bool) -> Result<Outcome> {
        let shared = &self.host.shared;
        let instructions = prompts::worker(&shared.skills, isolated);
        let mut agent = provider::connect(shared.launch(&self.choice, cwd, instructions, false)?);
        let reply = agent.turn(&self.brief, Mode::Yolo, &self.host)?;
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
        // Missing only after /new forgot the tasks.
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

/// Waits for the workers after the user's model stopped talking. Returns the results it has not
/// read, or `None` when there are none.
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
