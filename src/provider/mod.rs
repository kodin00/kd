//! Drivers for the vendor CLIs.
//!
//! kd never reads, stores or sends a provider's credentials. Each driver runs the vendor's own,
//! unmodified CLI, which keeps its login to itself, and translates its protocol to
//! [`AgentEvent`]s. This is the approach T3 Code takes.

pub mod acp;
pub mod auth;
pub mod claude;
pub mod codex;
pub mod models;
pub mod policy;
pub mod speed;

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result};

use crate::{
    config::{Mode, ProviderConfig, ProviderId},
    event::{AgentEvent, Decision, PermissionRequest},
    mcp::catalog::McpServer,
    paths::Paths,
    process::{Spec, which},
};

/// The engine, as seen by a driver.
pub trait Host: Send + Sync {
    fn emit(&self, event: AgentEvent);
    /// Blocks until the user answered. Denies when nobody can.
    fn ask(&self, request: PermissionRequest) -> Decision;
    fn cancelled(&self) -> bool;
}

/// What a finished turn produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub images: Vec<PathBuf>,
    pub cancelled: bool,
}

/// A conversation with one vendor CLI.
pub trait Agent: Send {
    fn turn(&mut self, prompt: &str, mode: Mode, host: &dyn Host) -> Result<Reply>;
}

/// Everything a driver needs to start.
#[derive(Debug, Clone)]
pub struct Launch {
    pub provider: ProviderId,
    pub spec: Spec,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// kd's standing instructions for this seat.
    pub instructions: String,
    /// The provider's own session id to continue.
    pub resume: Option<String>,
    /// What the session to continue has cost already.
    pub spent: f64,
    /// Servers from other harnesses. The provider loads its own by itself.
    pub mcp: Vec<McpServer>,
    /// Socket of kd's own MCP server.
    pub socket: Option<PathBuf>,
    /// Whether the user trusts what the project ships, as Claude Code remembers it.
    pub trusted: bool,
    /// The user's project. The working directory may be a worktree of it.
    pub project: PathBuf,
    /// This kd executable, which providers run as the MCP bridge.
    pub kd: PathBuf,
    /// Private directory for files that may hold secrets.
    pub scratch: PathBuf,
    /// Where Codex keeps its state, to pick up generated images.
    pub codex_home: PathBuf,
}

/// Starts the driver for a provider.
#[must_use]
pub fn connect(launch: Launch) -> Box<dyn Agent> {
    match launch.provider {
        ProviderId::Claude => Box::new(claude::Claude::new(launch)),
        ProviderId::Antigravity | ProviderId::Kiro => Box::new(acp::Acp::new(launch)),
        ProviderId::Codex => Box::new(codex::Codex::new(launch)),
    }
}

/// Finds a provider's executable.
pub fn locate(
    id: ProviderId,
    config: &ProviderConfig,
    paths: &Paths,
    path: &str,
) -> Result<PathBuf> {
    let name = config.bin.as_deref().unwrap_or(id.default_bin());
    which(name, path, &paths.home).with_context(|| {
        format!(
            "{} is not installed (`{name}` not found). See {}",
            id.label(),
            auth::docs(id)
        )
    })
}

/// What to tell a user whose provider has no sign-in.
fn signed_out(id: ProviderId) -> anyhow::Error {
    anyhow::anyhow!(
        "{} is not signed in. Use `/login {id}`, or run `kd login {id}` in a shell",
        id.label()
    )
}

/// Environment for a provider's process.
#[must_use]
pub fn environment(id: ProviderId, config: &ProviderConfig) -> BTreeMap<String, Option<String>> {
    let mut env = BTreeMap::new();
    // Set when kd itself runs inside Claude Code; the child is a session of its own.
    env.insert("CLAUDECODE".to_string(), None);
    if id == ProviderId::Antigravity {
        // Ambient Google keys would silently replace the account the user signed in with.
        for key in [
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "GOOGLE_CLOUD_PROJECT",
            "GOOGLE_GENAI_USE_VERTEXAI",
        ] {
            env.insert(key.to_string(), None);
        }
    }
    env.extend(config.env.iter().map(|(k, v)| (k.clone(), Some(v.clone()))));
    env
}

/// One line that says what a tool call is about.
#[must_use]
pub fn describe(input: &serde_json::Value) -> String {
    const KEYS: [&str; 12] = [
        "command",
        "cmd",
        "CommandLine",
        "file_path",
        "path",
        "notebook_path",
        "pattern",
        "url",
        "query",
        "description",
        "task",
        "name",
    ];
    KEYS.iter()
        .find_map(|key| input.get(key).and_then(|value| value.as_str()))
        .map_or_else(
            || match input {
                serde_json::Value::Null => String::new(),
                serde_json::Value::Object(map) if map.is_empty() => String::new(),
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            },
            str::to_string,
        )
}

#[cfg(test)]
pub mod testing {
    //! A host that records events and answers from a script.

    use super::*;
    use crate::process::Cancel;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Mutex};

    pub struct Recorder {
        pub events: Mutex<Vec<AgentEvent>>,
        pub asked: Mutex<Vec<PermissionRequest>>,
        pub answer: Decision,
        pub cancel: Cancel,
        /// Cancel as soon as this text streams in.
        pub cancel_on: Option<&'static str>,
    }

    impl Recorder {
        pub fn new(answer: Decision) -> Self {
            Self {
                events: Mutex::default(),
                asked: Mutex::default(),
                answer,
                cancel: Cancel::default(),
                cancel_on: None,
            }
        }

        pub fn text(&self) -> String {
            self.events
                .lock()
                .unwrap()
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect()
        }

        pub fn has(&self, event: &AgentEvent) -> bool {
            self.events.lock().unwrap().contains(event)
        }
    }

    impl Host for Recorder {
        fn emit(&self, event: AgentEvent) {
            if let (Some(wanted), AgentEvent::Text { text }) = (self.cancel_on, &event)
                && text.contains(wanted)
            {
                self.cancel.cancel();
            }
            self.events.lock().unwrap().push(event);
        }

        fn ask(&self, request: PermissionRequest) -> Decision {
            self.asked.lock().unwrap().push(request);
            self.answer
        }

        fn cancelled(&self) -> bool {
            self.cancel.is_cancelled()
        }
    }

    /// Writes an executable shell script.
    pub fn script(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A `codex app-server` as a shell script. The code in `turn` runs for every turn, with the
    /// request in `$line`; `say` sends a line, and `continue` skips the regular end of the turn.
    /// Arguments and requests are logged in the working directory.
    pub fn codex_server(turn: &str) -> String {
        let done = codex_note(
            "turn/completed",
            r#""turn":{"id":"turn-1","status":"completed","error":null}"#,
        );
        format!(
            r#"say() {{ printf '%s\n' "$1"; }}
echo "$@" >> codex.args
while read -r line; do
printf '%s\n' "$line" >> codex.log
id=$(printf '%s' "$line" | sed 's/^{{"id":\([0-9]*\).*/\1/')
case "$line" in
*'"method":"initialize"'*) say '{{"id":'$id',"result":{{}}}}' ;;
*'"method":"account/read"'*) say '{{"id":'$id',"result":{{"account":{{"type":"chatgpt"}},"requiresOpenaiAuth":true}}}}' ;;
*'"method":"thread/start"'*) say '{{"id":'$id',"result":{{"thread":{{"id":"x-1"}},"model":"gpt-6.2-sol"}}}}' ;;
*'"method":"thread/resume"'*) say '{{"id":'$id',"result":{{"thread":{{"id":"x-1"}},"model":"gpt-6.2-sol"}}}}' ;;
*'"method":"turn/start"'*) say '{{"id":'$id',"result":{{"turn":{{"id":"turn-1"}}}}}}'
{turn}
{done} ;;
esac
done"#
        )
    }

    /// Shell code for [`codex_server`] that sends a notification about its thread and turn.
    pub fn codex_note(method: &str, fields: &str) -> String {
        format!(
            r#"say '{{"method":"{method}","params":{{"threadId":"x-1","turnId":"turn-1",{fields}}}}}'"#
        )
    }

    /// A launch whose CLI is the given script.
    pub fn launch(provider: ProviderId, dir: &Path, body: &str) -> Launch {
        let bin = dir.join("bin").join(provider.default_bin());
        script(&bin, body);
        let project = dir.join("project");
        fs::create_dir_all(&project).unwrap();
        Launch {
            provider,
            spec: Spec {
                program: bin,
                cwd: project.clone(),
                ..Spec::default()
            },
            model: None,
            effort: None,
            instructions: String::new(),
            resume: None,
            spent: 0.0,
            mcp: Vec::new(),
            socket: None,
            trusted: false,
            project,
            kd: "/opt/kd".into(),
            scratch: dir.to_path_buf(),
            codex_home: dir.join("codex"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn describe_prefers_the_telling_field() {
        assert_eq!(
            describe(&json!({"description": "d", "command": "ls"})),
            "ls"
        );
        assert_eq!(describe(&json!({"a": 1})), r#"{"a":1}"#);
        assert_eq!(describe(&json!("x")), "x");
        assert_eq!(describe(&json!({})) + &describe(&json!(null)), "");
    }

    #[test]
    fn antigravity_drops_ambient_keys_but_keeps_configured_ones() {
        let config = ProviderConfig {
            env: BTreeMap::from([("GOOGLE_API_KEY".into(), "mine".into())]),
            ..ProviderConfig::default()
        };
        let env = environment(ProviderId::Antigravity, &config);
        assert_eq!(env["GEMINI_API_KEY"], None);
        assert_eq!(env["GOOGLE_API_KEY"].as_deref(), Some("mine"));
        assert!(!environment(ProviderId::Claude, &config).contains_key("GEMINI_API_KEY"));
    }

    #[test]
    fn locate_explains_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(dir.path());
        let config = ProviderConfig::default();
        let error = locate(ProviderId::Kiro, &config, &paths, "")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("kiro-cli") && error.contains("https://"),
            "{error}"
        );
        testing::script(&paths.home.join(".local/bin/kiro-cli"), "");
        assert!(locate(ProviderId::Kiro, &config, &paths, "").is_ok());
    }

    #[test]
    fn every_provider_connects() {
        let dir = tempfile::tempdir().unwrap();
        for id in ProviderId::ALL {
            drop(connect(testing::launch(id, dir.path(), "exit 0")));
        }
    }
}
