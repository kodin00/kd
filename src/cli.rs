//! Command line entry point.

mod doctor;
mod headless;
mod login;
mod style;

use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, IsTerminal, Read, Write},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
    },
    thread,
};

use anyhow::{Context, Result, bail};
use clap::{
    CommandFactory, Parser, Subcommand,
    builder::{PossibleValuesParser, TypedValueParser},
};
use clap_complete::Shell;
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
};

use crate::{
    config::{Config, Mode, ProviderId},
    engine::{self, Engine, Setup},
    event::{EngineEvent, UiAction},
    mcp::{
        catalog::{self, Transport},
        server,
    },
    paths::Paths,
    session::Session,
    skills,
    tui::{self, text::clean},
};

use style::Style;

/// The commented half of a config file that says what kd does anyway.
const TEMPLATE: &str = include_str!("cli/config.toml");

const EXAMPLES: &str = "\
Examples:
  kd                                    open the terminal interface
  kd run \"fix the failing test\"         one prompt, no interface
  git diff | kd run \"review this\" -     add standard input to the prompt
  kd --crew tukang=claude:sonnet        change a seat for this session
  kd -c                                 continue the last session here
  kd login kiro                         sign in with the vendor's own login";

#[derive(Debug, Parser)]
#[command(name = "kd", version, about = "KerjainDong: one terminal, a whole crew of coding agents.", after_help = EXAMPLES)]
struct Cli {
    #[command(flatten)]
    flags: Flags,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Debug, Default, clap::Args)]
struct Flags {
    /// Work in this directory instead of the current one
    #[arg(short = 'C', long, global = true, value_name = "PATH")]
    dir: Option<PathBuf>,
    /// What the crew may do without asking
    #[arg(short, long, global = true, value_parser = modes())]
    mode: Option<Mode>,
    /// Seat a crew member, e.g. `tukang=antigravity:neon`. Repeatable
    #[arg(long, global = true, value_name = "ROLE=PROVIDER[:MODEL][/EFFORT]")]
    crew: Vec<String>,
    /// Colour theme of the interface
    #[arg(long, global = true)]
    theme: Option<String>,
    /// Continue the last session in this directory
    #[arg(short, long = "continue", global = true, conflicts_with = "resume")]
    continue_last: bool,
    /// Continue a session from `kd sessions`
    #[arg(short, long, global = true, value_name = "ID")]
    resume: Option<String>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Run one prompt without the interface
    Run {
        /// The prompt. `-` stands for standard input
        prompt: Vec<String>,
        /// Print every event as one line of JSON
        #[arg(long)]
        json: bool,
    },
    /// Sign in to a provider, with the vendor's own login
    Login {
        #[arg(value_parser = providers())]
        provider: ProviderId,
        /// How to sign in. An unknown one lists the choices
        #[arg(long)]
        method: Option<String>,
    },
    /// Sign out of a provider
    Logout {
        #[arg(value_parser = providers())]
        provider: ProviderId,
    },
    /// Check what is installed and signed in
    Doctor,
    /// Show who sits where
    Crew,
    /// List the skills found in your harnesses
    Skills,
    /// List, trust and run the MCP servers found in your harnesses
    Mcp {
        #[command(subcommand)]
        command: Option<Mcp>,
    },
    /// List this directory's sessions
    Sessions,
    /// Write a config file to start from
    Init {
        /// Write your own config instead of this project's crew
        #[arg(long)]
        user: bool,
    },
    /// Print a shell completion script
    Completions { shell: Shell },
    /// Connect an agent to the running kd. Agents start this, not people
    #[command(hide = true)]
    Bridge { socket: PathBuf },
}

#[derive(Debug, Subcommand)]
enum Mcp {
    /// List every server and where it comes from
    List,
    /// Let a server from this repository run
    Trust { name: String },
    /// Take that back
    Untrust { name: String },
    /// Become a trusted server. Agents start this, not people
    #[command(hide = true)]
    Exec { name: String },
}

fn modes() -> impl TypedValueParser<Value = Mode> {
    PossibleValuesParser::new(Mode::ALL.map(Mode::id)).try_map(|value| value.parse::<Mode>())
}

fn providers() -> impl TypedValueParser<Value = ProviderId> {
    PossibleValuesParser::new(ProviderId::ALL.map(ProviderId::id))
        .try_map(|value| value.parse::<ProviderId>())
}

/// The process around a command, so that tests can bring their own.
struct App<'a> {
    paths: Paths,
    /// `PATH`, to find the vendor CLIs.
    path: String,
    kd: PathBuf,
    /// Whether a person sits at both ends.
    terminal: bool,
    style: Style,
    input: &'a mut dyn Read,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

/// Runs kd.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let style = Style::detect();
    match start(cli, style) {
        Ok(code) => code,
        // `kd skills | head` is not a failure.
        Err(error) if is_closed_pipe(&error) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{} {}", style.bad("kd:"), clean(&format!("{error:#}")));
            ExitCode::FAILURE
        }
    }
}

fn is_closed_pipe(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
}

fn start(cli: Cli, style: Style) -> Result<ExitCode> {
    if let Some(Cmd::Bridge { socket }) = &cli.command {
        server::bridge(socket, io::stdin(), io::stdout())?;
        return Ok(ExitCode::SUCCESS);
    }
    let dir = match &cli.flags.dir {
        Some(dir) => dir.clone(),
        None => env::current_dir().context("the current directory is gone")?,
    };
    let project =
        fs::canonicalize(&dir).with_context(|| format!("no directory {}", dir.display()))?;
    let mut app = App {
        paths: Paths::resolve(&project, |name| env::var(name).ok())?,
        path: env::var("PATH").unwrap_or_default(),
        kd: env::current_exe().context("kd cannot find itself")?,
        terminal: io::stdin().is_terminal() && io::stdout().is_terminal(),
        style,
        input: &mut io::stdin(),
        out: &mut io::stdout(),
        err: &mut io::stderr(),
    };
    app.dispatch(cli)
}

impl App<'_> {
    fn dispatch(&mut self, cli: Cli) -> Result<ExitCode> {
        let flags = cli.flags;
        match cli.command {
            None => return self.interface(&flags),
            Some(Cmd::Run { prompt, json }) => return self.run(&flags, &prompt, json),
            Some(Cmd::Doctor) => return self.doctor(&flags),
            Some(Cmd::Login { provider, method }) => self.login(provider, method.as_deref())?,
            Some(Cmd::Logout { provider }) => self.logout(provider)?,
            Some(Cmd::Crew) => self.crew(&flags)?,
            Some(Cmd::Skills) => self.skills()?,
            Some(Cmd::Mcp { command }) => self.mcp(command.unwrap_or(Mcp::List))?,
            Some(Cmd::Sessions) => self.sessions()?,
            Some(Cmd::Init { user }) => self.init(user)?,
            Some(Cmd::Completions { shell }) => {
                clap_complete::generate(shell, &mut Cli::command(), "kd", &mut self.out);
            }
            Some(Cmd::Bridge { .. }) => bail!("the bridge runs on its own"),
        }
        Ok(ExitCode::SUCCESS)
    }

    /// The config with the flags on top, and what was wrong with the files.
    fn config(&self, flags: &Flags) -> Result<(Config, Vec<String>)> {
        let (mut config, warnings) = Config::load(&self.paths)?;
        if let Some(mode) = flags.mode {
            config.mode = mode;
        }
        if let Some(theme) = &flags.theme {
            config.theme.clone_from(theme);
        }
        for assignment in &flags.crew {
            config.seat(assignment)?;
        }
        Ok((config, warnings))
    }

    fn setup(&self, flags: &Flags, config: Config, interactive: bool) -> Result<Setup> {
        let resume = match (&flags.resume, flags.continue_last) {
            (None, false) => None,
            (id, _) => Some(Session::find(&self.paths, id.as_deref())?),
        };
        Ok(Setup {
            config,
            paths: self.paths.clone(),
            path: self.path.clone(),
            kd: self.kd.clone(),
            interactive,
            resume,
        })
    }

    fn interface(&mut self, flags: &Flags) -> Result<ExitCode> {
        if !self.terminal {
            bail!("the interface needs a terminal. For scripts there is `kd run \"<prompt>\"`");
        }
        let (config, mut notices) = self.config(flags)?;
        notices.extend(catalog::discover(&self.paths).1);
        let boot = tui::Boot {
            theme: config.theme.clone(),
            mode: config.mode,
            project: self.project(),
            crew: config.roster(),
            skills: skills::discover(&self.paths)
                .into_iter()
                .map(|skill| skill.name)
                .collect(),
            notices,
        };
        let setup = self.setup(flags, config, true)?;
        let (sender, events) = mpsc::channel::<EngineEvent>();
        let (actions, inbox) = mpsc::channel();
        let engine = Engine::new(setup, sender)?;
        watch_signals(actions.clone())?;
        let worker = thread::spawn(move || engine.run(&inbox));
        let shown = tui::run(boot, &events, &actions);
        // Workers clean up their worktrees before kd leaves. Both may already be gone.
        let _ = actions.send(UiAction::Quit);
        let _ = worker.join();
        shown.map(|()| ExitCode::SUCCESS)
    }

    fn run(&mut self, flags: &Flags, words: &[String], json: bool) -> Result<ExitCode> {
        let prompt = self.prompt(words)?;
        let (config, warnings) = self.config(flags)?;
        for warning in warnings {
            writeln!(self.err, "{} {}", self.style.warn("!"), clean(&warning))?;
        }
        let setup = self.setup(flags, config, false)?;
        let (sender, events) = mpsc::channel();
        let (actions, inbox) = mpsc::channel();
        let engine = Engine::new(setup, sender)?;
        let stopped = watch_signals(actions.clone())?;
        let worker = thread::spawn(move || engine.run(&inbox));
        actions.send(UiAction::Prompt(prompt))?;
        let mut printer = headless::Printer::new(json, self.style, self.out, self.err);
        let result = printer.follow(&events);
        let _ = actions.send(UiAction::Quit);
        let _ = worker.join();
        let failed = result?;
        Ok(match (stopped.load(Ordering::SeqCst), failed) {
            (true, _) => ExitCode::from(130),
            (false, true) => ExitCode::FAILURE,
            (false, false) => ExitCode::SUCCESS,
        })
    }

    /// Joins the words, with standard input in place of `-`.
    fn prompt(&mut self, words: &[String]) -> Result<String> {
        let mut parts = words.to_vec();
        if parts.is_empty() && !self.terminal {
            parts.push("-".into());
        }
        if let Some(dash) = parts.iter().position(|word| word == "-") {
            let mut piped = String::new();
            self.input
                .read_to_string(&mut piped)
                .context("could not read standard input as text")?;
            parts[dash] = if parts.len() == 1 {
                piped
            } else {
                format!("\n\n{piped}")
            };
        }
        let prompt = parts.join(" ").trim().to_string();
        if prompt.is_empty() {
            bail!("nothing to do. Give a prompt: `kd run \"fix the failing test\"`");
        }
        Ok(prompt)
    }

    fn crew(&mut self, flags: &Flags) -> Result<()> {
        let (config, warnings) = self.config(flags)?;
        for (name, spec) in config.roster() {
            let about = config
                .crew
                .get(&name)
                .map_or("", |role| role.about.as_str());
            self.row(&name, &spec, about)?;
        }
        self.warn(&warnings)
    }

    fn skills(&mut self) -> Result<()> {
        let found = skills::discover(&self.paths);
        if found.is_empty() {
            writeln!(
                self.out,
                "No skills yet. kd looks in ~/.claude/skills, ~/.agents/skills and friends."
            )?;
        }
        for skill in found {
            self.row(
                &format!("/{}", skill.name),
                &skill.source,
                &skill.description,
            )?;
        }
        Ok(())
    }

    fn mcp(&mut self, command: Mcp) -> Result<()> {
        match command {
            Mcp::List => {
                let (servers, warnings) = catalog::discover(&self.paths);
                if servers.is_empty() {
                    writeln!(
                        self.out,
                        "No MCP servers in your harnesses or this project."
                    )?;
                }
                for server in servers {
                    let mark = if server.trusted {
                        self.style.good("●")
                    } else {
                        self.style.warn("○")
                    };
                    let line = clean(&engine::describe_server(&server));
                    writeln!(self.out, "{mark} {line}")?;
                }
                self.warn(&warnings)
            }
            Mcp::Trust { name } => {
                let server = catalog::discover(&self.paths)
                    .0
                    .into_iter()
                    .find(|server| server.name == name);
                catalog::trust(&self.paths, &name)?;
                let what = server
                    .map(|server| catalog::summary(&server))
                    .unwrap_or_default();
                let line = clean(&format!("{name}: {what}"));
                writeln!(self.out, "{} trusted {line}", self.style.good("●"))?;
                writeln!(self.out, "  If its definition changes, kd asks again.")?;
                Ok(())
            }
            Mcp::Untrust { name } => {
                catalog::untrust(&self.paths, &name)?;
                writeln!(
                    self.out,
                    "{} {} no longer runs",
                    self.style.warn("○"),
                    clean(&name)
                )?;
                Ok(())
            }
            Mcp::Exec { name } => {
                // Replaces kd, so this only returns when it failed.
                let error = self.server(&name)?.exec();
                Err(error).with_context(|| format!("could not start the MCP server {name}"))
            }
        }
    }

    /// The command of a trusted server.
    fn server(&self, name: &str) -> Result<Command> {
        let server = catalog::discover(&self.paths)
            .0
            .into_iter()
            .find(|server| server.name == name && server.trusted)
            .with_context(|| format!("no trusted MCP server is called {name}"))?;
        match server.transport {
            Transport::Stdio { command, args, env } => {
                let mut process = Command::new(command);
                process.args(args).envs(env);
                Ok(process)
            }
            Transport::Http { .. } => bail!("{name} is not a local server"),
        }
    }

    fn sessions(&mut self) -> Result<()> {
        let sessions = Session::list(&self.paths);
        if sessions.is_empty() {
            writeln!(self.out, "No sessions in this directory yet.")?;
        }
        for session in sessions {
            self.row(&session.id, &session.age(), &session.title)?;
        }
        Ok(())
    }

    fn init(&mut self, user: bool) -> Result<()> {
        let dir = if user {
            self.paths.config.clone()
        } else {
            self.paths.project.join(".kd")
        };
        let (settings, crew) = TEMPLATE.split_once("# crew\n").unwrap_or_default();
        let settings = if user { settings } else { "" };
        let seats = toml::to_string(&BTreeMap::from([("crew", Config::default().crew)]))?;
        let text = format!("{settings}{crew}{seats}");
        fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
        let file = dir.join("config.toml");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)
            .and_then(|mut opened| opened.write_all(text.as_bytes()))
            .with_context(|| format!("could not write {}", file.display()))?;
        writeln!(
            self.out,
            "{} wrote {}",
            self.style.good("✓"),
            file.display()
        )?;
        Ok(())
    }

    /// The project directory, with `~` for the home directory.
    fn project(&self) -> String {
        match self.paths.project.strip_prefix(&self.paths.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => self.paths.project.display().to_string(),
        }
    }

    /// One line of a listing: a name, a short fact and the rest dimmed.
    fn row(&mut self, name: &str, fact: &str, rest: &str) -> Result<()> {
        let flat = |text: &str| tui::text::truncate(&tui::text::one_line(text), 72);
        let (name, fact, rest) = (flat(name), flat(fact), flat(rest));
        let line = format!(
            "{}{}  {fact}{}  {}",
            self.style.strong(&name),
            pad(&name, 22),
            pad(&fact, 22),
            self.style.dim(&rest)
        );
        writeln!(self.out, "{}", line.trim_end())?;
        Ok(())
    }

    fn warn(&mut self, warnings: &[String]) -> Result<()> {
        for warning in warnings {
            writeln!(self.out, "{} {}", self.style.warn("!"), clean(warning))?;
        }
        Ok(())
    }
}

/// The spaces that bring `text` to `width` cells.
fn pad(text: &str, width: usize) -> String {
    " ".repeat(width.saturating_sub(tui::text::width(text)))
}

/// Turns the first signal into a clean stop. The second one ends kd on the spot.
fn watch_signals(actions: Sender<UiAction>) -> Result<Arc<AtomicBool>> {
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopped);
    thread::spawn(move || {
        for _ in &mut signals {
            if flag.swap(true, Ordering::SeqCst) {
                std::process::exit(130);
            }
            let _ = actions.send(UiAction::Cancel);
            let _ = actions.send(UiAction::Quit);
        }
    });
    Ok(stopped)
}

#[cfg(test)]
mod tests;
