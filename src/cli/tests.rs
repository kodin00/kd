use super::*;
use crate::{git::tests::repo, provider::testing::script};

/// kd in a sandbox with scripted vendor CLIs.
struct Desk {
    root: tempfile::TempDir,
    terminal: bool,
    input: String,
}

struct Outcome {
    code: Result<ExitCode>,
    out: String,
    err: String,
}

impl Outcome {
    /// Exit codes cannot be compared, only printed.
    fn succeeded(&self) -> bool {
        format!("{:?}", self.code) == format!("{:?}", Ok::<_, ()>(ExitCode::SUCCESS))
    }

    fn error(&self) -> String {
        format!("{:#}", self.code.as_ref().unwrap_err())
    }
}

impl Desk {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        repo(&root.path().join("project"));
        Self {
            root,
            terminal: false,
            input: String::new(),
        }
    }

    fn install(&self, name: &str, body: &str) {
        script(&self.root.path().join("bin").join(name), body);
    }

    fn file(&self, path: &str, text: &str) {
        let path = self.root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn kd(&self, args: &[&str]) -> Outcome {
        let cli = Cli::try_parse_from(std::iter::once(&"kd").chain(args)).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = App {
            paths: Paths::sandbox(self.root.path()),
            path: self.root.path().join("bin").display().to_string(),
            kd: "/opt/kd".into(),
            terminal: self.terminal,
            style: Style::default(),
            input: &mut self.input.as_bytes(),
            out: &mut out,
            err: &mut err,
        }
        .dispatch(cli);
        Outcome {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }
}

/// Answers the version, the sign-in, the list of models and prompts.
const CLAUDE: &str = r#"case "$*" in
--version) echo "9.9.9 (Claude Code)"; exit ;;
"auth status --json") echo '{"loggedIn":true}'; exit ;;
esac
read -r prompt
case "$prompt" in *'"initialize"'*)
  echo '{"type":"control_response","response":{"subtype":"success","request_id":"1","response":{"models":[{"value":"opus","resolvedModel":"claude-opus-5-6","displayName":"Opus 5.6","description":"For complex work","supportedEffortLevels":["low","high"]}]}}}'
  exit ;;
esac
printf '%s\n' "$prompt" >> "$(dirname "$0")/prompts"
echo '{"type":"system","subtype":"init","session_id":"c-1","model":"claude-opus-5-6"}'
echo '{"type":"result","is_error":false,"result":"done","usage":{"input_tokens":1,"output_tokens":2}}'"#;

#[test]
fn the_command_line_is_consistent() {
    Cli::command().debug_assert();
    for wrong in [
        &["kd", "login", "aol"][..],
        &["kd", "--mode", "yolo"],
        &["kd", "-c", "-r", "x"],
    ] {
        assert!(Cli::try_parse_from(wrong).is_err(), "{wrong:?}");
    }
    let desk = Desk::new();
    assert!(desk.kd(&["completions", "bash"]).out.contains("_kd()"));
    assert!(desk.kd(&["bridge", "/x"]).error().contains("on its own"));
}

#[test]
fn runs_one_prompt() {
    let mut desk = Desk::new();
    desk.install("claude", CLAUDE);
    assert!(
        desk.kd(&["run", "x"]).err.contains("Pick a model first"),
        "nothing is chosen for the user"
    );
    let first = desk.kd(&["run", "-m", "opus", "fix", "it"]);
    assert!(
        first.succeeded() && first.out == "done\n",
        "{:?} {}",
        first.code,
        first.err
    );
    desk.input = "the diff".into();
    assert!(
        desk.kd(&["run", "-c", "--json", "review", "-"])
            .out
            .contains(r#""event":"turn_finished""#)
    );
    assert!(desk.kd(&["run", "-m", "claude"]).succeeded());
    let prompts = fs::read_to_string(desk.root.path().join("bin/prompts")).unwrap();
    for part in ["fix it", "the diff"] {
        assert!(prompts.contains(part), "{part} in {prompts}");
    }
    let sessions = desk.kd(&["sessions"]).out;
    assert_eq!(sessions.lines().count(), 3, "{sessions}");
    assert!(sessions.contains("just now") && sessions.contains("fix it"));
    desk.input.clear();
    assert!(desk.kd(&["run"]).error().contains("nothing to do"));
    assert!(
        desk.kd(&["run", "--resume", "zzz", "x"])
            .error()
            .contains("no session `zzz`")
    );
}

#[test]
fn a_failed_turn_is_a_failed_command() {
    let desk = Desk::new();
    desk.install("claude", CLAUDE);
    assert!(
        desk.kd(&["run", "-m", "llama", "x"])
            .error()
            .contains("no model like `llama`")
    );
    desk.kd(&["run", "-m", "opus", "x"]);
    desk.install("claude", "echo kaput >&2; exit 3");
    let failed = desk.kd(&["run", "-c", "x"]);
    assert!(!failed.succeeded() && failed.code.is_ok());
    assert!(failed.err.contains("kaput"), "{}", failed.err);
}

#[test]
fn the_interface_wants_a_terminal() {
    let desk = Desk::new();
    assert!(desk.kd(&[]).error().contains("kd run"));
}

#[test]
fn signs_in_and_checks() {
    let desk = Desk::new();
    assert!(
        desk.kd(&["login", "claude"])
            .error()
            .contains("not installed")
    );
    desk.install("claude", r#"case "$*" in "auth login --console") touch "$0.in" ;; "auth logout") rm "$0.in" ;; "auth status --json") [ -e "$0.in" ] && echo '{"loggedIn":true}' ;; *) exit 1 ;; esac"#);
    assert!(
        desk.kd(&["login", "claude"])
            .error()
            .contains("did not finish")
    );
    assert!(
        desk.kd(&["login", "claude", "--method", "fax"])
            .error()
            .contains("Pick one of: subscription")
    );
    let done = desk.kd(&["login", "claude", "--method", "console"]);
    assert!(
        done.succeeded()
            && done.out.contains("never sees your credentials")
            && done.out.contains("ready")
    );
    assert!(
        desk.kd(&["logout", "claude"])
            .out
            .contains("signed out of Claude Code")
    );
    assert!(
        desk.kd(&["logout", "claude"])
            .error()
            .contains("signing out")
    );
    desk.install("codex", r#"[ "$*" = login ]"#);
    assert!(desk.kd(&["login", "codex"]).error().contains("still says"));
}

#[test]
fn antigravity_is_checked_by_opening_a_session() {
    let desk = Desk::new();
    let agy = |answer: &str| {
        format!(
            r#"[ "$*" = "acp --login" ] && exit 0
while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"protocolVersion\":1,\"agentCapabilities\":{{}},\"authMethods\":[]}}}}" ;;
    *'"session/new"'*) echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,{answer}}}" ;;
    *) [ -n "$id" ] && echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{}}}}" ;;
  esac
done"#
        )
    };
    desk.install("agy", &agy(r#"\"result\":{\"sessionId\":\"a-1\"}"#));
    let done = desk.kd(&["login", "antigravity"]);
    assert!(
        done.succeeded() && done.out.contains("Antigravity is ready"),
        "{:?}",
        done.code
    );
    desk.install(
        "agy",
        &agy(r#"\"error\":{\"code\":-32000,\"message\":\"auth\"}"#),
    );
    let refused = desk.kd(&["login", "antigravity"]).error();
    assert!(refused.contains("kd login antigravity"), "{refused}");
}

#[test]
fn the_doctor_knows_who_can_work() {
    let desk = Desk::new();
    let sick = desk.kd(&["doctor"]);
    assert!(!sick.succeeded() && sick.out.contains("No provider is ready"));
    desk.install("claude", CLAUDE);
    desk.install("codex", r#"[ "$*" = --version ] && echo codex-cli 1"#);
    desk.install("agy", "echo 1.0");
    desk.file(
        "project/.mcp.json",
        r#"{"mcpServers":{"db":{"command":"db"}}}"#,
    );
    let fine = desk.kd(&["doctor"]);
    assert!(fine.succeeded(), "{}", fine.out);
    for part in [
        "9.9.9 (Claude Code)",
        "signed in",
        "signed out",
        "kd login codex",
        "sign-in unknown",
        "not installed",
        "1 waiting",
    ] {
        assert!(fine.out.contains(part), "{part} in {}", fine.out);
    }
    fs::remove_dir_all(desk.root.path().join("project/.git")).unwrap();
    assert!(desk.kd(&["doctor"]).out.contains("not a git repository"));
}

#[test]
fn lists_what_the_harnesses_have() {
    let desk = Desk::new();
    assert!(desk.kd(&["skills"]).out.contains("No skills yet"));
    assert!(desk.kd(&["mcp"]).out.contains("No MCP servers"));
    assert!(desk.kd(&["sessions"]).out.contains("No sessions"));
    desk.file(
        "home/.claude/skills/ship/SKILL.md",
        "---\nname: ship\ndescription: Ships \u{1b}[2Jit.\n---\nGo.\n",
    );
    let skills = desk.kd(&["skills"]).out;
    assert!(skills.contains("/ship") && skills.contains("claude") && !skills.contains('\u{1b}'));
    desk.install("claude", CLAUDE);
    let models = desk.kd(&["models"]).out;
    for part in [
        "Claude Opus 5.6",
        "claude:claude-opus-5-6",
        "Kiro is not installed",
    ] {
        assert!(models.contains(part), "{part} in {models}");
    }
}

#[test]
fn project_servers_run_only_when_trusted() {
    let desk = Desk::new();
    desk.file("project/.mcp.json", r#"{"mcpServers":{"db":{"command":"/no/such/db","args":["x"]},"web":{"type":"http","url":"https://x.test/mcp"}}}"#);
    assert!(desk.kd(&["mcp", "list"]).out.contains("kd mcp trust db"));
    assert!(
        desk.kd(&["mcp", "exec", "db"])
            .error()
            .contains("no trusted MCP server")
    );
    assert!(
        desk.kd(&["mcp", "trust", "db"])
            .out
            .contains("trusted db: /no/such/db (1 arg)")
    );
    desk.kd(&["mcp", "trust", "web"]);
    assert!(
        desk.kd(&["mcp", "exec", "web"])
            .error()
            .contains("not a local server")
    );
    assert!(
        desk.kd(&["mcp", "untrust", "db"])
            .out
            .contains("no longer runs")
    );
    assert!(
        desk.kd(&["mcp", "exec", "db"])
            .error()
            .contains("no trusted")
    );
    assert!(desk.kd(&["mcp", "trust", "ghost"]).code.is_err());
}

#[test]
fn init_writes_the_defaults_once() {
    let desk = Desk::new();
    assert!(desk.kd(&["init"]).succeeded());
    let config = Config::load(&Paths::sandbox(desk.root.path())).unwrap();
    assert_eq!(config, Config::default());
    assert!(desk.kd(&["init"]).error().contains("could not write"));
}

#[test]
fn names_the_project_after_its_directory() {
    let desk = Desk::new();
    let mut nothing = io::empty();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut app = App {
        paths: Paths::sandbox(desk.root.path()),
        path: String::new(),
        kd: PathBuf::new(),
        terminal: false,
        style: Style::default(),
        input: &mut nothing,
        out: &mut out,
        err: &mut err,
    };
    assert_eq!(app.project(), "project");
    app.paths.project = "/".into();
    assert_eq!(app.project(), "/");
    assert!(is_closed_pipe(
        &io::Error::from(io::ErrorKind::BrokenPipe).into()
    ));
}
