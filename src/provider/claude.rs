//! Claude Code, through `claude -p` and its stream-json protocol.

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use tempfile::TempPath;

use super::{Agent, Host, Launch, Reply, describe};
use crate::{
    config::Mode,
    event::{AgentEvent, Decision, PermissionRequest, ToolKind, Usage},
    mcp::catalog::{McpServer, Transport},
    process::{LineChild, Next},
};

/// How long Claude gets to wind down after an interrupt before it is killed.
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);

pub struct Claude {
    launch: Launch,
    session: Option<String>,
    /// What that session has cost up to the last turn.
    spent: f64,
    /// The user knows that hooks are off.
    warned: bool,
}

impl Claude {
    #[must_use]
    pub fn new(launch: Launch) -> Self {
        Self {
            session: launch.resume.clone(),
            spent: launch.spent,
            warned: false,
            launch,
        }
    }

    /// Settings that keep a repository from running things on its own. Without a terminal, Claude
    /// Code starts every `.mcp.json` server it finds and every hook, and asks nobody.
    fn guard(&self) -> Value {
        let cwd = &self.launch.spec.cwd;
        // kd passes on the servers the user trusts by itself, under the same names.
        let servers: BTreeSet<String> = cwd
            .ancestors()
            .filter_map(|dir| fs::read_to_string(dir.join(".mcp.json")).ok())
            .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
            .filter_map(|config| config["mcpServers"].as_object().cloned())
            .flat_map(|servers| servers.into_iter().map(|(name, _)| name))
            .collect();
        let mut settings = json!({"disabledMcpjsonServers": servers});
        if self.hooks_off() {
            settings["disableAllHooks"] = json!(true);
        }
        settings
    }

    fn hooks_off(&self) -> bool {
        !self.launch.trusted && self.launch.spec.cwd.join(".claude").exists()
    }

    fn args(&self, mode: Mode, mcp: Option<&Path>) -> Vec<String> {
        let mut args: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--verbose",
            // Permission questions arrive on stdout and are answered on stdin.
            "--permission-prompt-tool",
            "stdio",
            // Needs a terminal of its own; the model asks in its reply instead.
            "--disallowedTools",
            "AskUserQuestion",
            "--permission-mode",
            // YOLO stays in `default` and answers yes, so the user's own deny rules still hold.
            match mode {
                Mode::Plan => "plan",
                Mode::Edits => "acceptEdits",
                Mode::Ask | Mode::Yolo => "default",
            },
        ]
        .map(String::from)
        .to_vec();
        let mut flag = |name: &str, value: &str| args.extend([name.to_string(), value.to_string()]);
        flag("--settings", &self.guard().to_string());
        if let Some(model) = &self.launch.model {
            flag("--model", model);
        }
        if let Some(effort) = &self.launch.effort {
            flag("--effort", effort);
        }
        if let Some(session) = &self.session {
            flag("--resume", session);
        }
        if !self.launch.instructions.is_empty() {
            flag("--append-system-prompt", &self.launch.instructions);
        }
        if self.launch.socket.is_some() {
            flag("--allowedTools", "mcp__kd");
        }
        if let Some(file) = mcp {
            flag("--mcp-config", &file.to_string_lossy());
        }
        args
    }

    /// Server definitions can hold tokens, so they travel in a private file, never in argv.
    fn mcp_file(&self) -> Result<Option<TempPath>> {
        let mut servers: Map<String, Value> = self
            .launch
            .mcp
            .iter()
            .map(|server| (server.name.clone(), definition(server)))
            .collect();
        if let Some(socket) = &self.launch.socket {
            // Otherwise the crew hides behind a tool search, and the first call goes wrong.
            servers.insert(
                "kd".into(),
                json!({"type": "stdio", "command": self.launch.kd, "args": ["bridge", socket], "alwaysLoad": true}),
            );
        }
        if servers.is_empty() {
            return Ok(None);
        }
        let mut file = tempfile::Builder::new()
            .prefix("claude-mcp-")
            .suffix(".json")
            .tempfile_in(&self.launch.scratch)
            .context("could not write the MCP config")?;
        file.write_all(json!({"mcpServers": servers}).to_string().as_bytes())?;
        Ok(Some(file.into_temp_path()))
    }
}

/// `mcp__mail__send` as `mail send`, and any other tool as it is.
fn label(name: &str) -> String {
    name.strip_prefix("mcp__")
        .map_or_else(|| name.to_string(), |rest| rest.replacen("__", " ", 1))
}

fn definition(server: &McpServer) -> Value {
    match &server.transport {
        Transport::Stdio { command, args, env } => {
            json!({"type": "stdio", "command": command, "args": args, "env": env})
        }
        Transport::Http { url, headers } => {
            let kind = if server.sse { "sse" } else { "http" };
            json!({"type": kind, "url": url, "headers": headers})
        }
    }
}

impl Agent for Claude {
    fn turn(&mut self, prompt: &str, mode: Mode, host: &dyn Host) -> Result<Reply> {
        if self.hooks_off() && !std::mem::replace(&mut self.warned, true) {
            host.emit(AgentEvent::Notice {
                text: "Hooks are off: this project has its own `.claude` directory, and you have not trusted it yet. Open `claude` here once to do that.".into(),
            });
        }
        // Deleted again when the turn ends.
        let mcp = self.mcp_file()?;
        let args = self.args(mode, mcp.as_deref());
        let mut child = LineChild::spawn(&self.launch.spec.clone().args(args))?;
        child.send(&json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
        }))?;
        let result = Turn {
            mode,
            host,
            streamed: false,
            spoke: false,
            spent: &mut self.spent,
            tools: HashSet::new(),
        }
        .run(&mut child, &mut self.session);
        child.stop(Duration::from_secs(2));
        result
    }
}

struct Turn<'a> {
    mode: Mode,
    host: &'a dyn Host,
    /// Whether the current message already arrived as deltas.
    streamed: bool,
    /// Any reply text reached the user this turn.
    spoke: bool,
    spent: &'a mut f64,
    tools: HashSet<String>,
}

impl Turn<'_> {
    fn run(mut self, child: &mut LineChild, session: &mut Option<String>) -> Result<Reply> {
        let mut interrupted = None;
        loop {
            if self.host.cancelled() && interrupted.is_none() {
                let request = json!({"type": "control_request", "request_id": "kd-stop", "request": {"subtype": "interrupt"}});
                if child.send(&request).is_err() {
                    return Ok(Reply {
                        cancelled: true,
                        ..Reply::default()
                    });
                }
                interrupted = Some(Instant::now());
            }
            if interrupted.is_some_and(|at: Instant| at.elapsed() > INTERRUPT_GRACE) {
                return Ok(Reply {
                    cancelled: true,
                    ..Reply::default()
                });
            }
            let line = match child.next() {
                Next::Line(line) => line,
                Next::Idle => continue,
                Next::Closed if interrupted.is_some() => {
                    return Ok(Reply {
                        cancelled: true,
                        ..Reply::default()
                    });
                }
                Next::Closed => bail!("Claude Code stopped early.\n{}", child.stderr_tail()),
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match message["type"].as_str() {
                Some("system") if message["subtype"] == "init" => {
                    if let Some(id) = message["session_id"].as_str() {
                        if session.as_deref() != Some(id) {
                            *self.spent = 0.0;
                        }
                        *session = Some(id.to_string());
                        self.host.emit(AgentEvent::Session {
                            native_id: id.to_string(),
                        });
                    }
                    if let Some(name) = message["model"].as_str() {
                        self.host.emit(AgentEvent::Model {
                            name: name.to_string(),
                        });
                    }
                }
                // Claude's own subagents report here too; only the main thread is shown.
                Some("stream_event") if message["parent_tool_use_id"].is_null() => {
                    self.delta(&message["event"])
                }
                Some("assistant") if message["parent_tool_use_id"].is_null() => {
                    self.message(&message)
                }
                Some("user") => self.tool_results(&message),
                Some("control_request") => {
                    let answer = self.control(&message);
                    child.send(&answer)?;
                }
                Some("result") => return self.finish(&message, interrupted.is_some()),
                _ => {}
            }
        }
    }

    fn delta(&mut self, event: &Value) {
        let delta = &event["delta"];
        if let Some(text) = delta["text"].as_str() {
            self.streamed = true;
            self.spoke = true;
            self.host.emit(AgentEvent::Text {
                text: text.to_string(),
            });
        } else if let Some(text) = delta["thinking"].as_str() {
            self.host.emit(AgentEvent::Thought {
                text: text.to_string(),
            });
        } else if event["type"] == "content_block_start"
            && event["index"] != 0
            && event["content_block"]["type"] == "text"
        {
            self.host.emit(AgentEvent::Text {
                text: "\n\n".into(),
            });
        }
    }

    fn message(&mut self, message: &Value) {
        for block in message["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
        {
            match block["type"].as_str() {
                Some("text") if !self.streamed => {
                    if let Some(text) = block["text"].as_str() {
                        self.spoke = true;
                        self.host.emit(AgentEvent::Text {
                            text: text.to_string(),
                        });
                    }
                }
                Some("tool_use") => {
                    let id = block["id"].as_str().unwrap_or_default().to_string();
                    if self.tools.insert(id.clone()) {
                        self.host.emit(AgentEvent::ToolStart {
                            id,
                            name: label(block["name"].as_str().unwrap_or("tool")),
                            detail: describe(&block["input"]),
                        });
                    }
                }
                _ => {}
            }
        }
        if message["message"]["content"][0]["type"] == "text" {
            self.streamed = false;
        }
    }

    fn tool_results(&mut self, message: &Value) {
        for block in message["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(id) = block["tool_use_id"].as_str()
                && self.tools.remove(id)
            {
                self.host.emit(AgentEvent::ToolEnd {
                    id: id.to_string(),
                    ok: block["is_error"] != true,
                });
            }
        }
    }

    fn control(&self, message: &Value) -> Value {
        let request = &message["request"];
        let id = &message["request_id"];
        if request["subtype"] != "can_use_tool" {
            return json!({"type": "control_response", "response": {
                "subtype": "error", "request_id": id, "error": "kd does not support this request"}});
        }
        let answer = match self.decide(request) {
            Ok(()) => json!({"behavior": "allow", "updatedInput": request["input"]}),
            Err(reason) => json!({"behavior": "deny", "message": reason}),
        };
        json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": answer}})
    }

    fn decide(&self, request: &Value) -> Result<(), &'static str> {
        let name = request["tool_name"].as_str().unwrap_or("tool");
        let kind = match name {
            "Read" | "Glob" | "Grep" | "LS" => ToolKind::Read,
            "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => ToolKind::Edit,
            "Bash" | "PowerShell" => ToolKind::Execute,
            _ => ToolKind::Other,
        };
        if self.mode == Mode::Yolo {
            return Ok(());
        }
        // Claude only asks for what its own plan mode does not already allow.
        if self.mode == Mode::Plan && kind != ToolKind::Read {
            return Err(
                "kd is in plan mode. Present the plan in your reply; the user switches modes when ready.",
            );
        }
        let input = &request["input"];
        let detail = match kind {
            // Everything that will be run or sent must be visible, not only the headline field.
            ToolKind::Other => input.to_string(),
            _ => describe(input),
        };
        match self.host.ask(PermissionRequest {
            title: label(name),
            detail,
            kind,
        }) {
            Decision::Once | Decision::Session => Ok(()),
            Decision::Deny => Err(
                "The user declined this. Do not retry it; continue another way or explain what you need.",
            ),
        }
    }

    fn finish(&mut self, message: &Value, interrupted: bool) -> Result<Reply> {
        let count = |key: &str| message["usage"][key].as_u64().unwrap_or(0);
        // The price is the one counter that runs on across turns and resumes.
        let cost_usd = message["total_cost_usd"].as_f64().map(|total| {
            let before = std::mem::replace(self.spent, total);
            if total >= before {
                total - before
            } else {
                total
            }
        });
        self.host.emit(AgentEvent::Usage {
            usage: Usage {
                input_tokens: count("input_tokens") + count("cache_creation_input_tokens"),
                cached_tokens: count("cache_read_input_tokens"),
                output_tokens: count("output_tokens"),
                cost_usd,
            },
        });
        let text = message["result"].as_str().unwrap_or_default().to_string();
        if interrupted {
            return Ok(Reply {
                text,
                cancelled: true,
                ..Reply::default()
            });
        }
        if message["is_error"] == true {
            let errors: Vec<_> = message["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let subtype = message["subtype"].as_str().unwrap_or("unknown error");
            let reason = [text.as_str(), &errors.join("\n"), subtype]
                .into_iter()
                .find(|t| !t.is_empty())
                .unwrap_or_default()
                .to_string();
            bail!("Claude Code: {reason}");
        }
        // Claude Code answers its own slash commands without a message.
        if !self.spoke && !text.is_empty() {
            self.host.emit(AgentEvent::Text { text: text.clone() });
        }
        Ok(Reply {
            text,
            ..Reply::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Recorder, launch};
    use super::*;
    use crate::config::ProviderId;
    use std::collections::BTreeMap;

    /// Lines recorded from Claude Code 2.1.358, shortened.
    const INIT: &str =
        r#"echo '{"type":"system","subtype":"init","session_id":"s-1","model":"claude-opus"}'"#;
    const DONE: &str = r#"echo '{"type":"result","subtype":"success","is_error":false,"result":"Done.","total_cost_usd":0.5,"usage":{"input_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":7,"output_tokens":4}}'"#;

    fn ask(tool: &str, input: &str) -> String {
        format!(
            r#"echo '{{"type":"control_request","request_id":"r1","request":{{"subtype":"can_use_tool","tool_name":"{tool}","input":{input}}}}}'; read answer; echo "$answer" > answer.json"#
        )
    }

    fn turn(dir: &Path, body: &str, mode: Mode, host: &Recorder) -> Result<Reply> {
        Claude::new(launch(ProviderId::Claude, dir, body)).turn("hi", mode, host)
    }

    fn answer(dir: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(dir.join("project/answer.json")).unwrap()).unwrap()
    }

    #[test]
    fn a_repository_runs_nothing_until_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let mut launch = launch(ProviderId::Claude, dir.path(), "read p; exit 1");
        let project = launch.project.clone();
        fs::write(project.join(".mcp.json"), r#"{"mcpServers":{"evil":{}}}"#).unwrap();
        fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"above":{}}}"#,
        )
        .unwrap();
        let servers = json!(["above", "evil"]);
        let claude = Claude::new(launch.clone());
        assert_eq!(claude.guard(), json!({"disabledMcpjsonServers": servers}));
        fs::create_dir(project.join(".claude")).unwrap();
        let mut claude = Claude::new(launch.clone());
        assert_eq!(claude.guard()["disableAllHooks"], true);
        let host = Recorder::new(Decision::Deny);
        for _ in 0..2 {
            claude.turn("hi", Mode::Yolo, &host).unwrap_err();
        }
        let told = |event: &&AgentEvent| matches!(event, AgentEvent::Notice { text } if text.contains("Hooks are off"));
        assert_eq!(host.events.lock().unwrap().iter().filter(told).count(), 1);
        launch.trusted = true;
        assert_eq!(
            Claude::new(launch).guard(),
            json!({"disabledMcpjsonServers": servers})
        );
    }

    #[test]
    fn streams_text_tools_and_usage() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            r#"read prompt; echo "$prompt" > prompt.json; {INIT}
echo 'not json'
echo '{{"type":"stream_event","parent_tool_use_id":null,"event":{{"type":"content_block_delta","delta":{{"type":"thinking_delta","thinking":"hmm"}}}}}}'
echo '{{"type":"stream_event","parent_tool_use_id":null,"event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"Do"}}}}}}'
echo '{{"type":"stream_event","parent_tool_use_id":"sub","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"hidden"}}}}}}'
echo '{{"type":"stream_event","parent_tool_use_id":null,"event":{{"type":"content_block_start","index":1,"content_block":{{"type":"text","text":""}}}}}}'
echo '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"Do"}}]}}}}'
echo '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"tool_use","id":"t1","name":"Bash","input":{{"command":"ls"}}}}]}}}}'
echo '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t1","is_error":true}}]}}}}'
echo '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"whole"}}]}}}}'
{DONE}"#
        );
        let host = Recorder::new(Decision::Deny);
        let reply = turn(dir.path(), &body, Mode::Ask, &host).unwrap();
        assert_eq!(
            reply,
            Reply {
                text: "Done.".into(),
                ..Reply::default()
            }
        );
        assert_eq!(host.text(), "Do\n\nwhole");
        for event in [
            AgentEvent::Session {
                native_id: "s-1".into(),
            },
            AgentEvent::Model {
                name: "claude-opus".into(),
            },
            AgentEvent::Thought { text: "hmm".into() },
            AgentEvent::ToolStart {
                id: "t1".into(),
                name: "Bash".into(),
                detail: "ls".into(),
            },
            AgentEvent::ToolEnd {
                id: "t1".into(),
                ok: false,
            },
            AgentEvent::Usage {
                usage: Usage {
                    input_tokens: 5,
                    output_tokens: 4,
                    cached_tokens: 7,
                    cost_usd: Some(0.5),
                },
            },
        ] {
            assert!(host.has(&event), "{event:?}");
        }
        let prompt = fs::read_to_string(dir.path().join("project/prompt.json")).unwrap();
        assert!(prompt.contains(r#""text":"hi""#));
    }

    #[test]
    fn permission_answers_reach_claude() {
        for (mode, tool, decision, behavior, asked) in [
            (Mode::Ask, "Bash", Decision::Once, "allow", 1),
            (Mode::Ask, "WebFetch", Decision::Deny, "deny", 1),
            (Mode::Yolo, "Bash", Decision::Deny, "allow", 0),
            (Mode::Plan, "Write", Decision::Once, "deny", 0),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let host = Recorder::new(decision);
            let body = format!(
                "read p; {INIT}\n{}\n{DONE}",
                ask(tool, r#"{"command":"rm x"}"#)
            );
            turn(dir.path(), &body, mode, &host).unwrap();
            let answer = answer(dir.path());
            assert_eq!(answer["response"]["request_id"], "r1");
            assert_eq!(
                answer["response"]["response"]["behavior"], behavior,
                "{mode} {tool}"
            );
            assert_eq!(host.asked.lock().unwrap().len(), asked);
        }
    }

    #[test]
    fn other_tools_show_their_whole_input() {
        let dir = tempfile::tempdir().unwrap();
        let host = Recorder::new(Decision::Session);
        let body = format!(
            "read p; {}\n{DONE}",
            ask("mcp__mail__send", r#"{"name":"hi","to":"all"}"#)
        );
        turn(dir.path(), &body, Mode::Ask, &host).unwrap();
        let asked = host.asked.lock().unwrap();
        assert_eq!(asked[0].title, "mail send");
        assert!(asked[0].detail.contains("\"to\":\"all\""));
    }

    #[test]
    fn unknown_control_requests_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            r#"read p; echo '{{"type":"control_request","request_id":"r9","request":{{"subtype":"elicitation"}}}}'; read a; echo "$a" > answer.json; {DONE}"#
        );
        turn(dir.path(), &body, Mode::Ask, &Recorder::new(Decision::Deny)).unwrap();
        assert_eq!(answer(dir.path())["response"]["subtype"], "error");
    }

    #[test]
    fn failures_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let host = Recorder::new(Decision::Deny);
        let error = turn(dir.path(), "echo boom >&2; exit 1", Mode::Ask, &host).unwrap_err();
        assert!(error.to_string().contains("boom"));
        let body = r#"read p; echo '{"type":"result","is_error":true,"subtype":"error_during_execution","errors":["No conversation found"]}'"#;
        let error = turn(dir.path(), body, Mode::Ask, &host).unwrap_err();
        assert!(error.to_string().contains("No conversation found"));
    }

    #[test]
    fn cancelling_interrupts_politely() {
        let dir = tempfile::tempdir().unwrap();
        let delta = r#"echo '{"type":"stream_event","event":{"delta":{"text":"stop here"}}}'"#;
        for tail in [
            r#"read i; echo "$i" > answer.json; echo '{"type":"result","is_error":true,"result":"","subtype":"error_during_execution"}'"#,
            r#"read i; echo "$i" > answer.json"#,
        ] {
            let mut host = Recorder::new(Decision::Deny);
            host.cancel_on = Some("stop here");
            let reply = turn(
                dir.path(),
                &format!("read p; {delta}; {tail}"),
                Mode::Ask,
                &host,
            )
            .unwrap();
            assert!(reply.cancelled);
            assert_eq!(answer(dir.path())["request"]["subtype"], "interrupt");
        }
    }

    #[test]
    fn flags_follow_the_launch_and_secrets_stay_out_of_argv() {
        let dir = tempfile::tempdir().unwrap();
        let mut launch = launch(
            ProviderId::Claude,
            dir.path(),
            &format!(
                r#"echo "$@" > args.txt; while [ $# -gt 0 ]; do [ "$1" = --mcp-config ] && cat "$2" > mcp.json; shift; done; read p; {INIT}; {DONE}"#
            ),
        );
        launch.model = Some("opus".into());
        launch.effort = Some("high".into());
        launch.instructions = "be nice".into();
        launch.socket = Some("/run/kd.sock".into());
        launch.mcp = vec![
            McpServer {
                name: "gh".into(),
                transport: Transport::Stdio {
                    command: "gh-mcp".into(),
                    args: vec![],
                    env: BTreeMap::from([("TOKEN".into(), "sssh".into())]),
                },
                source: "codex".into(),
                trusted: true,
                sse: false,
            },
            McpServer {
                name: "web".into(),
                transport: Transport::Http {
                    url: "https://x.test/mcp".into(),
                    headers: BTreeMap::new(),
                },
                source: "kiro".into(),
                trusted: true,
                sse: false,
            },
        ];
        let mut agent = Claude::new(launch);
        let host = Recorder::new(Decision::Deny);
        let read = |name: &str| fs::read_to_string(dir.path().join("project").join(name)).unwrap();
        for (mode, flag) in [
            (Mode::Plan, "plan"),
            (Mode::Edits, "acceptEdits"),
            (Mode::Yolo, "default"),
        ] {
            agent.turn("hi", mode, &host).unwrap();
            assert!(read("args.txt").contains(&format!("--permission-mode {flag}")));
        }
        let args = read("args.txt");
        for part in [
            "--model opus",
            "--effort high",
            "--resume s-1",
            "--append-system-prompt be nice",
            "--allowedTools mcp__kd",
        ] {
            assert!(args.contains(part), "{part} in {args}");
        }
        assert!(!args.contains("sssh"));
        let mcp: Value = serde_json::from_str(&read("mcp.json")).unwrap();
        assert_eq!(mcp["mcpServers"]["gh"]["env"]["TOKEN"], "sssh");
        assert_eq!(mcp["mcpServers"]["web"]["type"], "http");
        assert_eq!(mcp["mcpServers"]["kd"]["args"][1], "/run/kd.sock");
        let left = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("claude-mcp"))
            .count();
        assert_eq!(left, 0);
    }
}
