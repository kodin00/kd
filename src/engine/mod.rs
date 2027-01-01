//! The session: the model the user talks to, its workers, and everything they share.
//!
//! The engine runs on its own thread. It takes [`UiAction`]s, and reports [`EngineEvent`]s. A turn
//! runs on a second thread, so that cancelling and picking a model work in the middle of it.

pub mod models;
mod prompts;
mod workers;

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{Receiver, Sender},
    },
    thread,
};

use anyhow::{Context, Result};

use crate::{
    config::{Config, Mode, ProviderId},
    event::{
        AgentEvent, Decision, EngineEvent, LaneId, MAIN, ModelInfo, PermissionRequest, UiAction,
        Usage,
    },
    git::Repo,
    mcp::{
        catalog::{self, McpServer},
        server,
    },
    paths::Paths,
    process::Cancel,
    provider::{self, Agent, Host, Launch},
    session::{Choice, Session},
    skills::{self, Skill},
};

/// How often finished workers may wake the user's model for one prompt.
const MAX_WAKES: usize = 25;

/// What a session starts with.
pub struct Setup {
    pub config: Config,
    pub paths: Paths,
    /// `PATH`, to find the vendor CLIs.
    pub path: String,
    /// This executable.
    pub kd: PathBuf,
    /// The model to talk to, when it is not the one picked last.
    pub model: Option<String>,
    pub resume: Option<Session>,
}

/// State every lane can reach.
struct Shared {
    config: Mutex<Config>,
    paths: Paths,
    path: String,
    kd: PathBuf,
    repo: Option<Repo>,
    skills: Vec<Skill>,
    mcp: Vec<McpServer>,
    events: Sender<EngineEvent>,
    session: Mutex<Session>,
    /// The model the user talks to. `None` until they picked one.
    model: Mutex<Option<Choice>>,
    /// What the providers offered when they were last asked.
    offers: Mutex<BTreeMap<ProviderId, Vec<ModelInfo>>>,
    /// Stops the current turn and its workers.
    cancel: Mutex<Cancel>,
    tasks: Mutex<Vec<workers::Task>>,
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

    fn launch(
        &self,
        choice: &Choice,
        cwd: PathBuf,
        instructions: String,
        lead: bool,
    ) -> Result<Launch> {
        let provider = choice.model.provider;
        let config = lock(&self.config).provider(provider);
        let program = provider::locate(provider, &config, &self.paths, &self.path)?;
        Ok(Launch {
            provider,
            spec: crate::process::Spec {
                program,
                args: Vec::new(),
                env: provider::environment(provider, &config),
                cwd,
            },
            model: Some(choice.model.id.clone()),
            effort: choice.effort.clone(),
            trusted: catalog::claude_trusts(&self.paths),
            project: self.paths.project.clone(),
            instructions,
            resume: None,
            spent: 0.0,
            // The provider loads its own servers. Untrusted ones are never started.
            mcp: self
                .mcp
                .iter()
                .filter(|server| server.trusted && server.source != provider.id())
                .cloned()
                .collect(),
            socket: Some(
                self.scratch
                    .path()
                    .join(if lead { "lead" } else { "worker" }),
            ),
            kd: self.kd.clone(),
            scratch: self.scratch.path().to_path_buf(),
            codex_home: self.paths.codex.clone(),
        })
    }

    /// Copies generated images into the project, where the other models can use them.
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

    fn ask(&self, _: PermissionRequest) -> Decision {
        Decision::Once
    }

    fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// The process of the user's model, and the choice it was started for.
#[derive(Default)]
struct Lead {
    agent: Option<(Choice, Box<dyn Agent>)>,
    /// Whether that process has finished a turn. If not, its saved session may be the problem.
    proven: bool,
    /// Told to the model with the next prompt.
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
        // What is wrong with a server of another harness is for `kd mcp` to say, not for every start.
        let (mcp, _) = catalog::discover(&setup.paths);
        let scratch = tempfile::Builder::new()
            .prefix("kd-")
            .tempdir()
            .context("could not create a private directory")?;
        let resumed = setup.resume.is_some();
        let session = setup
            .resume
            .unwrap_or_else(|| Session::new(&setup.paths.project));
        let model = session.model.clone().or_else(|| models::last(&setup.paths));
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
            events,
            model: Mutex::new(model),
            offers: Mutex::default(),
            session: Mutex::new(session),
            cancel: Mutex::default(),
            tasks: Mutex::default(),
            changed: Condvar::new(),
            next_lane: AtomicU32::new(last_task + 1),
            git: Mutex::default(),
            scratch,
        });
        for (name, lead) in [("lead", true), ("worker", false)] {
            let tools = workers::KdTools {
                shared: Arc::clone(&shared),
                lead,
            };
            server::listen(&shared.scratch.path().join(name), Arc::new(tools))?;
        }
        if let Some(wanted) = &setup.model {
            let choice = shared.resolve(wanted)?;
            *lock(&shared.model) = Some(choice);
        }
        if let Some(choice) = &*lock(&shared.model) {
            shared.emit(EngineEvent::ModelChanged {
                model: choice.model.clone(),
            });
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
        Ok(Self {
            shared,
            lead: Arc::default(),
            busy: Arc::default(),
        })
    }

    /// The model the user talks to, if they ever picked one.
    #[must_use]
    pub fn model(&self) -> Option<ModelInfo> {
        lock(&self.shared.model)
            .as_ref()
            .map(|choice| choice.model.clone())
    }

    /// Serves actions until [`UiAction::Quit`] or until the sender is gone.
    pub fn run(self, actions: &Receiver<UiAction>) {
        let mut turn = None;
        for action in actions {
            let busy = self.busy.load(Ordering::SeqCst);
            match action {
                UiAction::Quit => break,
                UiAction::Cancel => lock(&self.shared.cancel).cancel(),
                UiAction::ListModels => self.shared.refresh_models(),
                UiAction::SetModel(wanted) => self.set_model(wanted, busy),
                UiAction::SetMode(_) | UiAction::SetCrew(_) => {}
                UiAction::Show(what) => self.shared.notice(self.show(&what)),
                _ if busy => self.shared.notice("Still working. Cancel first, or wait."),
                UiAction::Undo => match self.undo() {
                    Ok(text) => self.shared.notice(text),
                    Err(error) => self.shared.notice(format!("Could not undo: {error:#}")),
                },
                UiAction::NewSession => {
                    *lock(&self.shared.session) = Session::new(&self.shared.paths.project);
                    *lock(&self.lead) = Lead::default();
                    lock(&self.shared.tasks).clear();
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

    /// Finding a model may have to ask the vendors' CLIs, so a running turn is not kept waiting for
    /// it. Without one, the next prompt has to wait for the answer.
    fn set_model(&self, wanted: String, busy: bool) {
        let shared = Arc::clone(&self.shared);
        let set = move || match shared.resolve(&wanted) {
            Ok(choice) => {
                if let Err(error) = models::remember(&shared.paths, &choice) {
                    shared.notice(format!("Could not remember this model: {error:#}"));
                }
                let model = choice.model.clone();
                *lock(&shared.model) = Some(choice);
                shared.emit(EngineEvent::ModelChanged { model });
            }
            Err(error) => shared.notice(format!("{error:#}")),
        };
        if busy {
            thread::spawn(set);
        } else {
            set();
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
            workers::settle(&shared);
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
    let choice = lock(&shared.model)
        .clone()
        .context("Pick a model first: `/model`, or `kd run --model claude:opus`")?;
    let host = LaneHost {
        shared: Arc::clone(shared),
        lane: MAIN,
        cancel: cancel.clone(),
    };
    let mut text = expand_skill(shared, prompt)?;
    if let Some(note) = lead.note.take() {
        text = format!("[{note}]\n\n{text}");
    }
    if lead
        .agent
        .as_ref()
        .is_none_or(|(current, _)| *current != choice)
    {
        let (agent, briefing) = connect(shared, &choice)?;
        lead.agent = Some((choice, agent));
        lead.proven = false;
        if let Some(briefing) = briefing {
            text = format!("{briefing}\n\n---\n\nThe user's new message:\n{text}");
        }
    }
    let Some((_, agent)) = lead.agent.as_mut() else {
        unreachable!("it was just started")
    };
    let mut answer = String::new();
    for wake in 0.. {
        let reply = match agent.turn(&text, Mode::Yolo, &host) {
            Ok(reply) => reply,
            Err(_) if cancel.is_cancelled() => break,
            Err(error) => return Err(error),
        };
        lead.proven = true;
        for path in shared.keep_images(&reply.images, "main") {
            host.emit(AgentEvent::Image { path });
        }
        if !reply.text.is_empty() {
            answer = reply.text;
        }
        if reply.cancelled || cancel.is_cancelled() {
            break;
        }
        // The model may stop talking while its workers still work. Wake it with the results.
        let Some(news) = workers::collect(shared, cancel) else {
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

/// Starts the user's model. Returns a briefing when it does not already know the conversation.
fn connect(shared: &Shared, choice: &Choice) -> Result<(Box<dyn Agent>, Option<String>)> {
    let project = &shared.paths.project;
    let provider = choice.model.provider;
    let read_agents_md = provider == ProviderId::Claude
        && project.join("AGENTS.md").exists()
        && !project.join("CLAUDE.md").exists();
    let instructions = prompts::lead(&shared.skills, read_agents_md);
    let mut launch = shared.launch(choice, project.clone(), instructions, true)?;
    let mut session = lock(&shared.session);
    session.model = Some(choice.clone());
    if session.provider.replace(provider) != Some(provider) {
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
