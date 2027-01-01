//! Codex, through `codex exec --json`.
//!
//! `exec` cannot ask for approval, so kd maps modes to Codex's own sandbox instead of pretending:
//! plan and ask are read-only, edits may write inside the workspace.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Result, bail};
use serde_json::Value;

use super::{Agent, Host, Launch, Reply, describe};
use crate::{
    config::Mode,
    event::{AgentEvent, Usage},
    mcp::catalog::{McpServer, Transport},
    process::{LineChild, Next},
};

pub struct Codex {
    launch: Launch,
    thread: Option<String>,
    /// Codex reports totals for the whole thread. `None` until a baseline is known.
    counted: Option<Usage>,
}

impl Codex {
    #[must_use]
    pub fn new(launch: Launch) -> Self {
        let counted = launch.resume.is_none().then(Usage::default);
        Self {
            thread: launch.resume.clone(),
            counted,
            launch,
        }
    }

    /// Returns the arguments, and the environment that carries HTTP header values.
    fn args(&self, mode: Mode) -> (Vec<String>, Vec<(String, String)>) {
        let mut args = vec!["exec".to_string()];
        if self.thread.is_some() {
            args.push("resume".into());
        }
        args.extend(["--json", "--skip-git-repo-check"].map(String::from));
        if let Some(model) = &self.launch.model {
            args.extend(["--model".into(), model.clone()]);
        }
        let mut env = Vec::new();
        let sandbox = match mode {
            Mode::Plan | Mode::Ask => "read-only",
            Mode::Edits => "workspace-write",
            Mode::Yolo => "danger-full-access",
        };
        let mut set =
            |key: &str, value: String| args.extend(["-c".into(), format!("{key}={value}")]);
        set("approval_policy", quote("never"));
        set("sandbox_mode", quote(sandbox));
        if let Some(effort) = &self.launch.effort {
            set("model_reasoning_effort", quote(effort));
        }
        if let Some(socket) = &self.launch.socket {
            set(
                "mcp_servers.kd",
                format!(
                    "{{command={},args=[\"bridge\",{}],default_tools_approval_mode=\"approve\"}}",
                    quote(&self.launch.kd.to_string_lossy()),
                    quote(&socket.to_string_lossy())
                ),
            );
        }
        for (index, server) in self.launch.mcp.iter().enumerate() {
            if let Some(table) = self.server(index, server, &mut env) {
                set(&format!("mcp_servers.{}", quote(&server.name)), table);
            }
        }
        if let Some(thread) = &self.thread {
            args.push(thread.clone());
        }
        args.push("-".into());
        (args, env)
    }

    /// Codex only takes servers as arguments, which every local user can read. Commands are
    /// therefore started through `kd mcp exec`, and header values travel in the environment.
    fn server(
        &self,
        index: usize,
        server: &McpServer,
        env: &mut Vec<(String, String)>,
    ) -> Option<String> {
        Some(match &server.transport {
            Transport::Stdio { .. } => format!(
                "{{command={},args=[\"--dir\",{},\"mcp\",\"exec\",{}]}}",
                quote(&self.launch.kd.to_string_lossy()),
                quote(&self.launch.project.to_string_lossy()),
                quote(&server.name)
            ),
            // Codex only speaks streamable HTTP.
            Transport::Http { .. } if server.sse => return None,
            // A URL with credentials in it has no safe way in.
            Transport::Http { url, .. } if url.contains(['?', '@']) => return None,
            Transport::Http { url, headers } => {
                let headers: Vec<_> = headers
                    .iter()
                    .enumerate()
                    .map(|(at, (name, value))| {
                        let variable = format!("KD_MCP_{index}_{at}");
                        env.push((variable.clone(), value.clone()));
                        format!("{}={}", quote(name), quote(&variable))
                    })
                    .collect();
                format!(
                    "{{url={},env_http_headers={{{}}}}}",
                    quote(url),
                    headers.join(",")
                )
            }
        })
    }

    fn images(&self) -> HashSet<PathBuf> {
        let Some(thread) = &self.thread else {
            return HashSet::new();
        };
        images_in(&self.launch.codex_home.join("generated_images").join(thread))
    }
}

fn images_in(dir: &Path) -> HashSet<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect()
}

/// Quotes a TOML basic string.
fn quote(text: &str) -> String {
    toml::Value::String(text.to_string()).to_string()
}

impl Agent for Codex {
    fn turn(&mut self, prompt: &str, mode: Mode, host: &dyn Host) -> Result<Reply> {
        let (args, env) = self.args(mode);
        let mut spec = self.launch.spec.clone().args(args);
        spec.env
            .extend(env.into_iter().map(|(key, value)| (key, Some(value))));
        let before = self.images();
        let prompt = match &self.thread {
            None if !self.launch.instructions.is_empty() => {
                format!(
                    "{prompt}\n\n<kd_instructions>\n{}\n</kd_instructions>",
                    self.launch.instructions
                )
            }
            _ => prompt.to_string(),
        };
        let mut child = LineChild::spawn(&spec)?;
        // A child that died early explains itself on stderr, so a broken pipe is not the news.
        let _ = child.send_all(&prompt);
        let mut reply = Reply::default();
        let mut failure = None;
        loop {
            if host.cancelled() {
                reply.cancelled = true;
                break;
            }
            match child.next() {
                Next::Line(line) => {
                    if let Ok(event) = serde_json::from_str::<Value>(&line) {
                        self.event(&event, host, &mut reply, &mut failure);
                    }
                }
                Next::Idle => {}
                Next::Closed => break,
            }
        }
        let stderr = child.stderr_tail();
        child.stop(if reply.cancelled {
            Duration::ZERO
        } else {
            Duration::from_secs(2)
        });
        let mut images: Vec<_> = self.images().difference(&before).cloned().collect();
        images.sort();
        reply.images = images;
        if reply.cancelled {
            return Ok(reply);
        }
        match failure {
            Some(Some(message)) => bail!("Codex: {message}"),
            Some(None) => Ok(reply),
            None => bail!("Codex stopped early.\n{stderr}"),
        }
    }
}

impl Codex {
    /// `outcome` becomes `Some(None)` on success and `Some(Some(reason))` on failure.
    fn event(
        &mut self,
        event: &Value,
        host: &dyn Host,
        reply: &mut Reply,
        outcome: &mut Option<Option<String>>,
    ) {
        let item = &event["item"];
        let id = || item["id"].as_str().unwrap_or_default().to_string();
        match event["type"].as_str().unwrap_or_default() {
            "thread.started" => {
                if let Some(thread) = event["thread_id"].as_str() {
                    self.thread = Some(thread.to_string());
                    host.emit(AgentEvent::Session {
                        native_id: thread.to_string(),
                    });
                }
            }
            "item.completed" if item["type"] == "agent_message" => {
                let text = item["text"].as_str().unwrap_or_default();
                let gap = if reply.text.is_empty() { "" } else { "\n\n" };
                host.emit(AgentEvent::Text {
                    text: format!("{gap}{text}"),
                });
                reply.text = text.to_string();
            }
            "item.completed" if item["type"] == "reasoning" => {
                host.emit(AgentEvent::Thought {
                    text: item["text"].as_str().unwrap_or_default().to_string(),
                });
            }
            kind @ ("item.started" | "item.completed") => {
                let Some((name, detail)) = tool(item) else {
                    return;
                };
                // Some items, such as file changes, only ever complete.
                if kind == "item.started"
                    || item["status"] != "completed"
                    || item["type"] == "file_change"
                {
                    host.emit(AgentEvent::ToolStart {
                        id: id(),
                        name,
                        detail,
                    });
                }
                if kind == "item.completed" {
                    host.emit(AgentEvent::ToolEnd {
                        id: id(),
                        ok: item["status"] != "failed" && item["error"].is_null(),
                    });
                }
            }
            "turn.completed" => {
                self.usage(&event["usage"], host);
                *outcome = Some(None);
            }
            "turn.failed" | "error" => {
                let message = event["error"]["message"]
                    .as_str()
                    .or(event["message"].as_str());
                *outcome = Some(Some(message.unwrap_or("unknown error").to_string()));
            }
            _ => {}
        }
    }

    fn usage(&mut self, usage: &Value, host: &dyn Host) {
        let count = |key: &str| usage[key].as_u64().unwrap_or(0);
        let cached = count("cached_input_tokens");
        let total = Usage {
            input_tokens: count("input_tokens").saturating_sub(cached),
            cached_tokens: cached,
            output_tokens: count("output_tokens"),
            cost_usd: None,
        };
        if let Some(seen) = self.counted {
            host.emit(AgentEvent::Usage {
                usage: Usage {
                    input_tokens: total.input_tokens.saturating_sub(seen.input_tokens),
                    cached_tokens: total.cached_tokens.saturating_sub(seen.cached_tokens),
                    output_tokens: total.output_tokens.saturating_sub(seen.output_tokens),
                    cost_usd: None,
                },
            });
        }
        self.counted = Some(total);
    }
}

/// Name and detail of a tool-like item.
fn tool(item: &Value) -> Option<(String, String)> {
    let text = |key: &str| item[key].as_str().unwrap_or_default().to_string();
    Some(match item["type"].as_str()? {
        "command_execution" => ("Run command".into(), text("command")),
        "file_change" => {
            let paths: Vec<_> = item["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["path"].as_str())
                .collect();
            ("Edit files".into(), paths.join(", "))
        }
        "mcp_tool_call" => (
            format!("{}.{}", text("server"), text("tool")),
            describe(&item["arguments"]),
        ),
        "web_search" => ("Web search".into(), text("query")),
        "tool_call" => (text("tool"), String::new()),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Recorder, launch};
    use super::*;
    use crate::{config::ProviderId, event::Decision};
    use std::collections::BTreeMap;

    /// Shapes recorded from Codex 0.180.0.
    const TURN: &str = r#"echo "$@" > args.txt; env | grep KD_MCP > env.txt; cat > prompt.txt
echo '{"type":"thread.started","thread_id":"t-1"}'
echo '{"type":"item.started","item":{"id":"i0","type":"command_execution","command":"ls","status":"in_progress"}}'
echo '{"type":"item.completed","item":{"id":"i0","type":"command_execution","command":"ls","status":"completed"}}'
echo '{"type":"item.started","item":{"id":"i1","type":"mcp_tool_call","server":"kd","tool":"crew","arguments":{},"error":null,"status":"in_progress"}}'
echo '{"type":"item.completed","item":{"id":"i1","type":"mcp_tool_call","server":"kd","tool":"crew","arguments":{},"error":null,"status":"failed"}}'
echo '{"type":"item.completed","item":{"id":"i2","type":"file_change","changes":[{"path":"a.rs"},{"path":"b.rs"}],"status":"completed"}}'
echo '{"type":"item.completed","item":{"id":"i3","type":"reasoning","text":"hmm"}}'
echo '{"type":"item.completed","item":{"id":"i4","type":"todo_list"}}'
echo '{"type":"item.completed","item":{"id":"i5","type":"tool_call","tool":"image_generation"}}'
echo '{"type":"item.completed","item":{"id":"i6","type":"agent_message","text":"one"}}'
echo '{"type":"item.completed","item":{"id":"i7","type":"agent_message","text":"two"}}'"#;
    const DONE: &str = r#"echo '{"type":"turn.completed","usage":{"input_tokens":20,"cached_input_tokens":5,"output_tokens":10}}'"#;

    #[test]
    fn a_turn_streams_items_and_collects_images() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            "{TURN}\nmkdir -p {0}; echo x > {0}/cat.png\n{DONE}",
            dir.path().join("codex/generated_images/t-1").display()
        );
        let mut launch = launch(ProviderId::Codex, dir.path(), &body);
        launch.instructions = "draw".into();
        launch.model = Some("gpt-5.5".into());
        launch.effort = Some("low".into());
        launch.socket = Some("/run/kd.sock".into());
        let mut agent = Codex::new(launch);
        let host = Recorder::new(Decision::Deny);
        let reply = agent.turn("a cat", Mode::Ask, &host).unwrap();
        assert_eq!(
            (reply.text.as_str(), host.text().as_str()),
            ("two", "one\n\ntwo")
        );
        assert!(reply.images[0].ends_with("cat.png"));
        for event in [
            AgentEvent::Session {
                native_id: "t-1".into(),
            },
            AgentEvent::Thought { text: "hmm".into() },
            AgentEvent::ToolStart {
                id: "i0".into(),
                name: "Run command".into(),
                detail: "ls".into(),
            },
            AgentEvent::ToolEnd {
                id: "i0".into(),
                ok: true,
            },
            AgentEvent::ToolEnd {
                id: "i1".into(),
                ok: false,
            },
            AgentEvent::ToolStart {
                id: "i2".into(),
                name: "Edit files".into(),
                detail: "a.rs, b.rs".into(),
            },
            AgentEvent::ToolStart {
                id: "i5".into(),
                name: "image_generation".into(),
                detail: String::new(),
            },
            AgentEvent::Usage {
                usage: Usage {
                    input_tokens: 15,
                    cached_tokens: 5,
                    output_tokens: 10,
                    cost_usd: None,
                },
            },
        ] {
            assert!(host.has(&event), "{event:?}");
        }
        let read = |name: &str| fs::read_to_string(dir.path().join("project").join(name)).unwrap();
        assert!(read("prompt.txt").contains("draw"));
        let args = read("args.txt");
        for part in [
            "exec --json",
            "--model gpt-5.5",
            "sandbox_mode=\"read-only\"",
            "model_reasoning_effort=\"low\"",
            "mcp_servers.kd=",
        ] {
            assert!(args.contains(part), "{part} in {args}");
        }
        // The same thread again: old images and old tokens are not reported twice.
        let host = Recorder::new(Decision::Deny);
        let reply = agent.turn("more", Mode::Yolo, &host).unwrap();
        assert!(reply.images.is_empty());
        assert!(host.has(&AgentEvent::Usage {
            usage: Usage::default()
        }));
        assert_eq!(read("prompt.txt"), "more");
        let args = read("args.txt");
        assert!(
            args.contains("exec resume")
                && args.contains("t-1 -")
                && args.contains("danger-full-access")
        );
    }

    #[test]
    fn a_resumed_thread_has_no_baseline_yet() {
        let dir = tempfile::tempdir().unwrap();
        let mut launch = launch(
            ProviderId::Codex,
            dir.path(),
            &format!("cat >/dev/null; {DONE}"),
        );
        launch.resume = Some("t-0".into());
        let host = Recorder::new(Decision::Deny);
        Codex::new(launch).turn("hi", Mode::Edits, &host).unwrap();
        assert!(host.events.lock().unwrap().is_empty());
    }

    #[test]
    fn mcp_secrets_stay_out_of_argv() {
        let dir = tempfile::tempdir().unwrap();
        let mut launch = launch(ProviderId::Codex, dir.path(), &format!("{TURN}\n{DONE}"));
        let http = |name: &str, url: &str| McpServer {
            name: name.into(),
            transport: Transport::Http {
                url: url.into(),
                headers: BTreeMap::from([("Authorization".into(), "sssh-h".into())]),
            },
            source: "claude".into(),
            trusted: true,
            sse: false,
        };
        launch.mcp = vec![
            McpServer {
                name: "gh".into(),
                transport: Transport::Stdio {
                    command: "gh".into(),
                    args: vec!["sssh-a".into()],
                    env: BTreeMap::from([("T".into(), "sssh-e".into())]),
                },
                source: "claude".into(),
                trusted: true,
                sse: false,
            },
            http("web", "https://x.test/mcp"),
            http("leaky", "https://x.test/mcp?key=sssh-u"),
        ];
        Codex::new(launch)
            .turn("hi", Mode::Ask, &Recorder::new(Decision::Deny))
            .unwrap();
        let read = |name: &str| fs::read_to_string(dir.path().join("project").join(name)).unwrap();
        let args = read("args.txt");
        assert!(!args.contains("sssh") && !args.contains("leaky"), "{args}");
        assert!(args.contains(r#""mcp","exec","gh""#) && args.contains("KD_MCP_1_0"));
        assert_eq!(read("env.txt").trim(), "KD_MCP_1_0=sssh-h");
    }

    #[test]
    fn failures_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let run = |body: &str, host: &Recorder| {
            Codex::new(launch(ProviderId::Codex, dir.path(), body)).turn("hi", Mode::Ask, host)
        };
        let host = Recorder::new(Decision::Deny);
        let body =
            r#"cat >/dev/null; echo '{"type":"turn.failed","error":{"message":"no quota"}}'"#;
        assert!(
            run(body, &host)
                .unwrap_err()
                .to_string()
                .contains("no quota")
        );
        assert!(
            run("echo 'not signed in' >&2; exit 1", &host)
                .unwrap_err()
                .to_string()
                .contains("not signed in")
        );
        let mut host = Recorder::new(Decision::Deny);
        host.cancel_on = Some("stop");
        let body = r#"cat >/dev/null; echo '{"type":"item.completed","item":{"type":"agent_message","text":"stop"}}'; sleep 30"#;
        assert!(run(body, &host).unwrap().cancelled);
    }

    #[test]
    fn web_searches_are_tools() {
        let item = serde_json::json!({"type": "web_search", "query": "rust"});
        assert_eq!(tool(&item), Some(("Web search".into(), "rust".into())));
    }
}
