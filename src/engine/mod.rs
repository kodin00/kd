//! The session: one orchestrator, its crew, and everything they share.
//!
//! The engine runs on its own thread. It takes [`UiAction`]s, and reports [`EngineEvent`]s. A turn
//! runs on a second thread, so that cancelling and switching modes work in the middle of it.

mod crew;
mod prompts;

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result};

use crate::{
    config::{Config, LEAD, Mode, ProviderId, Role},
    event::{
        AgentEvent, Decision, EngineEvent, LaneId, MAIN, PermissionRequest, ToolKind, UiAction,
        Usage,
    },
    git::Repo,
    mcp::{
        catalog::{self, McpServer},
        server,
    },
    paths::Paths,
    process::Cancel,
    provider::{self, Agent, Host, Launch, policy},
    session::Session,
    skills::{self, Skill},
};

/// How often finished workers may wake the orchestrator for one prompt.
const MAX_WAKES: usize = 25;

/// What a session starts with.
pub struct Setup {
    pub config: Config,
    pub paths: Paths,
    /// `PATH`, to find the vendor CLIs.
    pub path: String,
    /// This executable.
    pub kd: PathBuf,
    /// Whether somebody is there to answer permission questions.
    pub interactive: bool,
    pub resume: Option<Session>,
}

/// State every lane can reach.
struct Shared {
    config: Mutex<Config>,
    paths: Paths,
    path: String,
    kd: PathBuf,
    interactive: bool,
    repo: Option<Repo>,
    skills: Vec<Skill>,
    mcp: Vec<McpServer>,
    events: Sender<EngineEvent>,
    session: Mutex<Session>,
    /// Stops the current turn and its workers.
    cancel: Mutex<Cancel>,
    /// Session-long grants, see [`grant_key`].
    grants: Mutex<HashSet<String>>,
    tasks: Mutex<Vec<crew::Task>>,
    /// Signalled whenever a task changes.
    changed: Condvar,
    next_lane: AtomicU32,
    /// Worktrees share one repository, and git locks it.
    git: Mutex<()>,
    /// Private directory with the sockets and short-lived config files.
    scratch: tempfile::TempDir,
}

/// Locks even after another lane panicked; its state is still the best there is.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn emit(&self, event: EngineEvent) {
        // The interface may already be gone while lanes wind down.
        let _ = self.events.send(event);
    }

    fn notice(&self, text: impl Into<String>) {
        self.emit(EngineEvent::Notice { text: text.into() });
    }

    fn open_lead_lane(&self) {
        let role = lock(&self.config).lead();
        self.emit(EngineEvent::LaneOpened {
            lane: MAIN,
            name: LEAD.into(),
            provider: role.provider,
            model: role.model,
            title: String::new(),
        });
    }

    fn mode(&self) -> Mode {
        lock(&self.config).mode
    }

    fn launch(
        &self,
        role: &Role,
        cwd: PathBuf,
        instructions: String,
        lead: bool,
    ) -> Result<Launch> {
        let config = lock(&self.config).provider(role.provider);
        let program = provider::locate(role.provider, &config, &self.paths, &self.path)?;
        Ok(Launch {
            provider: role.provider,
            spec: crate::process::Spec {
                program,
                args: Vec::new(),
                env: provider::environment(role.provider, &config),
                cwd,
            },
            model: role.model.clone(),
            effort: role.effort.clone(),
            trusted: catalog::claude_trusts(&self.paths),
            project: self.paths.project.clone(),
            instructions,
            resume: None,
            spent: 0.0,
            // The provider loads its own servers. Untrusted ones are never started.
            mcp: self
                .mcp
                .iter()
                .filter(|server| server.trusted && server.source != role.provider.id())
                .cloned()
                .collect(),
            socket: Some(self.scratch.path().join(if lead { "lead" } else { "crew" })),
            kd: self.kd.clone(),
            scratch: self.scratch.path().to_path_buf(),
            codex_home: self.paths.codex.clone(),
        })
    }

    /// Copies generated images into the project, where the rest of the crew can use them.
    fn keep_images(&self, images: &[PathBuf], folder: &str) -> Vec<PathBuf> {
        let dir = self.paths.project.join(".kd/assets").join(folder);
        if images.is_empty() {
            return Vec::new();
        }
        // A repository could ship `.kd` as a link to somewhere else.
        if [".kd", ".kd/assets"]
            .iter()
            .any(|part| self.paths.project.join(part).is_symlink())
        {
            self.notice(
                ".kd is a symbolic link, so generated images were not copied into the project.",
            );
            return Vec::new();
        }
        let mut kept = Vec::new();
        for image in images {
            let Some(name) = image.file_name() else {
                continue;
            };
            let target = dir.join(name);
            match fs::create_dir_all(&dir).and_then(|()| fs::copy(image, &target)) {
                Ok(_) => kept.push(target),
                Err(error) => self.notice(format!("could not keep {}: {error}", image.display())),
            }
        }
        kept
    }
}

/// One lane's view of the engine.
struct LaneHost {
    shared: Arc<Shared>,
    lane: LaneId,
    cancel: Cancel,
}

impl Host for LaneHost {
    fn emit(&self, event: AgentEvent) {
        match &event {
            AgentEvent::Usage { usage } => {
                let mut session = lock(&self.shared.session);
                let mut total = Usage::from(session.usage);
                total.add(*usage);
                session.usage = total.into();
                if self.lane == MAIN {
                    session.native_cost += usage.cost_usd.unwrap_or(0.0);
                }
            }
            AgentEvent::Session { native_id } if self.lane == MAIN => {
                let mut session = lock(&self.shared.session);
                if session.native_id.as_ref() != Some(native_id) {
                    session.native_id = Some(native_id.clone());
                    session.native_cost = 0.0;
                }
            }
            _ => {}
        }
        self.shared.emit(EngineEvent::Lane {
            lane: self.lane,
            agent: event,
        });
    }

    fn ask(&self, request: PermissionRequest) -> Decision {
        let key = grant_key(&request, &self.shared.paths.project);
        if key
            .as_ref()
            .is_some_and(|key| lock(&self.shared.grants).contains(key))
        {
            return Decision::Once;
        }
        if !self.shared.interactive {
            self.emit(AgentEvent::Notice {
                text: format!(
                    "Denied `{}`: nobody is here to ask. Use `--mode edits` or `--mode yolo`.",
                    request.title
                ),
            });
            return Decision::Deny;
        }
        let (reply, answer) = mpsc::channel();
        self.shared.emit(EngineEvent::Permission {
            lane: self.lane,
            request,
            reply,
        });
        loop {
            match answer.recv_timeout(Duration::from_millis(50)) {
                Ok(Decision::Session) => {
                    if let Some(key) = key {
                        lock(&self.shared.grants).insert(key);
                    }
                    return Decision::Session;
                }
                Ok(decision) => return decision,
                Err(RecvTimeoutError::Timeout) if !self.cancelled() => {}
                Err(_) => return Decision::Deny,
            }
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// What a session-long grant covers: one exact command, one tool, or edits inside the project.
/// Edits elsewhere get `None`, so they are asked about every time.
fn grant_key(request: &PermissionRequest, project: &Path) -> Option<String> {
    match request.kind {
        ToolKind::Execute => Some(format!("run {} {}", request.title, request.detail)),
        ToolKind::Read | ToolKind::Other => {
            Some(format!("use {} {:?}", request.title, request.kind))
        }
        ToolKind::Edit => {
            let paths: Vec<_> = request.detail.lines().map(PathBuf::from).collect();
            (policy::decide(Mode::Edits, ToolKind::Edit, &paths, project) == Some(Decision::Once))
                .then(|| "edit".into())
        }
    }
}

/// The orchestrator's process, and the seat it was started for.
#[derive(Default)]
struct Lead {
    agent: Option<(String, Box<dyn Agent>)>,
    /// Whether that process has finished a turn. If not, its saved session may be the problem.
    proven: bool,
    /// Told to the orchestrator with the next prompt.
    note: Option<String>,
}

/// A running session.
pub struct Engine {
    shared: Arc<Shared>,
    lead: Arc<Mutex<Lead>>,
    busy: Arc<AtomicBool>,
}

impl Engine {
    /// Prepares a session. Nothing is started until the first prompt.
    pub fn new(setup: Setup, events: Sender<EngineEvent>) -> Result<Self> {
        let (mcp, warnings) = catalog::discover(&setup.paths);
        let scratch = tempfile::Builder::new()
            .prefix("kd-")
            .tempdir()
            .context("could not create a private directory")?;
        let resumed = setup.resume.is_some();
        let session = setup
            .resume
            .unwrap_or_else(|| Session::new(&setup.paths.project));
        let repo = Repo::find(&setup.paths.project);
        // A resumed session must not reuse the branch names of its earlier workers.
        let last_task = repo
            .iter()
            .flat_map(|repo| repo.refs(&format!("refs/kd/{}/t", session.id)))
            .filter_map(|name| name.strip_suffix("-base")?.parse().ok())
            .max()
            .unwrap_or(MAIN);
        let shared = Arc::new(Shared {
            repo,
            skills: skills::discover(&setup.paths),
            mcp,
            config: Mutex::new(setup.config),
            paths: setup.paths,
            path: setup.path,
            kd: setup.kd,
            interactive: setup.interactive,
            events,
            session: Mutex::new(session),
            cancel: Mutex::default(),
            grants: Mutex::default(),
            tasks: Mutex::default(),
            changed: Condvar::new(),
            next_lane: AtomicU32::new(last_task + 1),
            git: Mutex::default(),
            scratch,
        });
        for (name, lead) in [("lead", true), ("crew", false)] {
            let tools = crew::KdTools {
                shared: Arc::clone(&shared),
                lead,
            };
            server::listen(&shared.scratch.path().join(name), Arc::new(tools))?;
        }
        for warning in warnings {
            shared.notice(warning);
        }
        if resumed {
            let session = lock(&shared.session);
            let last = session
                .history
                .last()
                .map(|turn| format!("\nLast reply: {}", turn.reply));
            shared.notice(format!(
                "Resumed \"{}\", {}.{}",
                session.title,
                session.age(),
                last.unwrap_or_default()
            ));
        }
        let engine = Self {
            shared,
            lead: Arc::default(),
            busy: Arc::default(),
        };
        engine.open_lead_lane();
        Ok(engine)
    }

    fn open_lead_lane(&self) {
        let role = lock(&self.shared.config).lead();
        self.shared.emit(EngineEvent::LaneOpened {
            lane: MAIN,
            name: LEAD.into(),
            provider: role.provider,
            model: role.model,
            title: String::new(),
        });
    }

    /// Serves actions until [`UiAction::Quit`] or until the sender is gone.
    pub fn run(self, actions: &Receiver<UiAction>) {
        let mut turn = None;
        for action in actions {
            let busy = self.busy.load(Ordering::SeqCst);
            match action {
                UiAction::Quit => break,
                UiAction::Cancel => lock(&self.shared.cancel).cancel(),
                UiAction::SetMode(mode) => {
                    lock(&self.shared.config).mode = mode;
                    self.shared.emit(EngineEvent::ModeChanged { mode });
                    if busy {
                        self.shared.notice("The running turn keeps its old mode. The new one applies from the next prompt.");
                    }
                }
                UiAction::ListModels => self.list_models(),
                UiAction::SetModel(_) => {
                    self.shared.notice("Models cannot be switched yet.");
                }
                UiAction::SetCrew(assignment) => self.set_crew(&assignment),
                UiAction::Show(what) => self.shared.notice(self.show(&what)),
                _ if busy => self
                    .shared
                    .notice("The crew is still working. Cancel first, or wait."),
                UiAction::Undo => match self.undo() {
                    Ok(text) => self.shared.notice(text),
                    Err(error) => self.shared.notice(format!("Could not undo: {error:#}")),
                },
                UiAction::NewSession => {
                    *lock(&self.shared.session) = Session::new(&self.shared.paths.project);
                    *lock(&self.lead) = Lead::default();
                    lock(&self.shared.tasks).clear();
                    lock(&self.shared.grants).clear();
                    self.shared.notice("New session.");
                }
                UiAction::Prompt(prompt) => turn = Some(self.start(prompt)),
            }
        }
        lock(&self.shared.cancel).cancel();
        self.shared.changed.notify_all();
        if let Some(turn) = turn {
            // Give agents the chance to stop cleanly before their processes are killed.
            let _ = turn.join();
        }
    }

    /// Asks every provider at once. Each answers when it is ready.
    fn list_models(&self) {
        for provider in ProviderId::ALL {
            let shared = Arc::clone(&self.shared);
            thread::spawn(move || {
                let config = lock(&shared.config).provider(provider);
                let found = provider::locate(provider, &config, &shared.paths, &shared.path)
                    .and_then(|program| {
                        let spec = crate::process::Spec {
                            program,
                            args: Vec::new(),
                            env: provider::environment(provider, &config),
                            cwd: shared.paths.project.clone(),
                        };
                        provider::models::list(provider, &spec)
                    });
                let (models, problem) = match found {
                    Ok(models) => (models, None),
                    Err(error) => (Vec::new(), Some(format!("{error:#}"))),
                };
                shared.emit(EngineEvent::Models {
                    provider,
                    models,
                    problem,
                });
            });
        }
    }

    fn set_crew(&self, assignment: &str) {
        let mut config = lock(&self.shared.config);
        match config.seat(assignment) {
            Ok(()) => {
                let crew = config.roster();
                drop(config);
                self.shared.emit(EngineEvent::CrewChanged { crew });
                if !self.busy.load(Ordering::SeqCst) {
                    self.shared.open_lead_lane();
                }
            }
            Err(error) => {
                drop(config);
                self.shared.notice(format!("{error:#}"));
            }
        }
    }

    fn start(&self, prompt: String) -> thread::JoinHandle<()> {
        self.busy.store(true, Ordering::SeqCst);
        let cancel = Cancel::default();
        *lock(&self.shared.cancel) = cancel.clone();
        self.shared.emit(EngineEvent::TurnStarted);
        let (shared, lead, busy) = (
            Arc::clone(&self.shared),
            Arc::clone(&self.lead),
            Arc::clone(&self.busy),
        );
        thread::spawn(move || {
            let mut lead = lock(&lead);
            let result = turn(&shared, &mut lead, &prompt, &cancel);
            if result.is_err() {
                // Start over with a fresh process next time, and with a briefing instead of the
                // saved session when that one never worked.
                lead.agent = None;
                if !std::mem::take(&mut lead.proven) {
                    lock(&shared.session).native_id = None;
                }
            }
            // Workers never outlive the turn that hired them.
            cancel.cancel();
            crew::settle(&shared);
            if let Err(error) = lock(&shared.session).save(&shared.paths) {
                shared.notice(format!("Could not save the session: {error:#}"));
            }
            busy.store(false, Ordering::SeqCst);
            shared.emit(EngineEvent::TurnFinished {
                error: result.err().map(|error| format!("{error:#}")),
            });
        })
    }

    fn undo(&self) -> Result<String> {
        let repo = self
            .shared
            .repo
            .as_ref()
            .context("this is not a git repository")?;
        let mut session = lock(&self.shared.session);
        let target = session
            .checkpoints
            .pop()
            .context("there is nothing to undo")?;
        let _guard = lock(&self.shared.git);
        session.snapshots += 1;
        let name = format!("refs/kd/{}/{}", session.id, session.snapshots);
        let current = repo.snapshot(&name)?;
        let count = repo.restore(&target, &current)?;
        session.save(&self.shared.paths)?;
        drop(session);
        if count == 0 {
            return Ok("No files had changed since the last prompt.".into());
        }
        lock(&self.lead).note =
            Some("The user reverted every file change made since their previous prompt.".into());
        Ok(format!(
            "Reverted {count} file(s). The undone state is kept at {name}"
        ))
    }

    fn show(&self, what: &str) -> String {
        let shared = &self.shared;
        match what {
            "crew" => lock(&shared.config)
                .roster()
                .iter()
                .map(|(name, spec)| format!("{name} = {spec}"))
                .collect::<Vec<_>>()
                .join("\n"),
            "skills" if shared.skills.is_empty() => "No skills found. See `kd skills`.".into(),
            "skills" => shared
                .skills
                .iter()
                .map(|s| format!("/{} ({})", s.name, s.source))
                .collect::<Vec<_>>()
                .join("\n"),
            "mcp" if shared.mcp.is_empty() => "No MCP servers found. See `kd mcp`.".into(),
            "mcp" => shared
                .mcp
                .iter()
                .map(describe_server)
                .collect::<Vec<_>>()
                .join("\n"),
            "usage" => {
                let usage = Usage::from(lock(&shared.session).usage);
                let cost = usage.cost_usd.map_or(String::new(), |cost| {
                    format!("\nreported cost ${cost:.4} (providers that report one)")
                });
                format!(
                    "input {}\ncached {}\noutput {}{cost}",
                    usage.input_tokens, usage.cached_tokens, usage.output_tokens
                )
            }
            "diff" => match &shared.repo {
                Some(repo) => repo.summary().unwrap_or_else(|error| format!("{error:#}")),
                None => "This is not a git repository.".into(),
            },
            other => format!("Nothing to show for `{other}`."),
        }
    }
}

/// `name (source): summary`, with a hint for servers that still need trust.
#[must_use]
pub fn describe_server(server: &McpServer) -> String {
    let hint = if server.trusted {
        String::new()
    } else {
        format!("  [not trusted, run `kd mcp trust {}`]", server.name)
    };
    format!(
        "{} ({}): {}{hint}",
        server.name,
        server.source,
        catalog::summary(server)
    )
}

/// Runs one prompt to the end, workers included.
fn turn(shared: &Arc<Shared>, lead: &mut Lead, prompt: &str, cancel: &Cancel) -> Result<()> {
    checkpoint(shared);
    let role = lock(&shared.config).lead();
    let host = LaneHost {
        shared: Arc::clone(shared),
        lane: MAIN,
        cancel: cancel.clone(),
    };
    let mut text = expand_skill(shared, prompt)?;
    if let Some(note) = lead.note.take() {
        text = format!("[{note}]\n\n{text}");
    }
    let seat = role.spec();
    if lead
        .agent
        .as_ref()
        .is_none_or(|(current, _)| *current != seat)
    {
        let (agent, briefing) = seat_lead(shared, &role)?;
        if lead.agent.replace((seat, agent)).is_some() {
            shared.open_lead_lane();
        }
        lead.proven = false;
        if let Some(briefing) = briefing {
            text = format!("{briefing}\n\n---\n\nThe user's new message:\n{text}");
        }
    }
    let Some((_, agent)) = lead.agent.as_mut() else {
        unreachable!("the seat was just filled")
    };
    let mut answer = String::new();
    for wake in 0.. {
        let reply = match agent.turn(&text, shared.mode(), &host) {
            Ok(reply) => reply,
            Err(_) if cancel.is_cancelled() => break,
            Err(error) => return Err(error),
        };
        lead.proven = true;
        for path in shared.keep_images(&reply.images, LEAD) {
            host.emit(AgentEvent::Image { path });
        }
        if !reply.text.is_empty() {
            answer = reply.text;
        }
        if reply.cancelled || cancel.is_cancelled() {
            break;
        }
        // The orchestrator may stop talking while its crew still works. Wake it with the results.
        let Some(news) = crew::collect(shared, cancel) else {
            break;
        };
        if wake == MAX_WAKES {
            host.emit(AgentEvent::Notice {
                text: "Stopped after too many rounds of delegated work.".into(),
            });
            break;
        }
        text = news;
    }
    lock(&shared.session).record(prompt, &answer);
    Ok(())
}

/// Starts the orchestrator. Returns a briefing when it does not already know the conversation.
fn seat_lead(shared: &Shared, role: &Role) -> Result<(Box<dyn Agent>, Option<String>)> {
    let project = &shared.paths.project;
    let read_agents_md = role.provider == ProviderId::Claude
        && project.join("AGENTS.md").exists()
        && !project.join("CLAUDE.md").exists();
    let instructions = prompts::lead(&lock(&shared.config), &shared.skills, read_agents_md);
    let mut launch = shared.launch(role, project.clone(), instructions, true)?;
    let mut session = lock(&shared.session);
    if session.provider.replace(role.provider) != Some(role.provider) {
        session.native_id = None;
    }
    launch.resume.clone_from(&session.native_id);
    launch.spent = session.native_cost;
    let briefing = if launch.resume.is_none() {
        session.briefing()
    } else {
        None
    };
    Ok((provider::connect(launch), briefing))
}

/// Records the files before a prompt, so that `/undo` can bring them back.
fn checkpoint(shared: &Shared) {
    let Some(repo) = &shared.repo else {
        return;
    };
    let mut session = lock(&shared.session);
    session.snapshots += 1;
    let name = format!("refs/kd/{}/{}", session.id, session.snapshots);
    let _guard = lock(&shared.git);
    match repo.snapshot(&name) {
        Ok(commit) => session.checkpoints.push(commit),
        Err(error) => shared.notice(format!("No undo point for this prompt: {error:#}")),
    }
}

/// Turns `/skill-name args` into the skill's text plus the arguments.
fn expand_skill(shared: &Shared, prompt: &str) -> Result<String> {
    let Some(command) = prompt.strip_prefix('/') else {
        return Ok(prompt.to_string());
    };
    let (name, arguments) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    let Some(skill) = skills::find(&shared.skills, name) else {
        return Ok(prompt.to_string());
    };
    Ok(format!(
        "Use the skill `{name}`:\n\n{}\n\nUser input: {}",
        skills::load(skill)?,
        arguments.trim()
    ))
}

#[cfg(test)]
mod tests;
