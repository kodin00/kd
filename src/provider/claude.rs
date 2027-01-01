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

use super::{Agent, Host, Launch, Reply, describe, models::full_name, signed_out, speed::Meter};
use crate::{
    config::{Mode, ProviderId},
    event::{AgentEvent, Usage},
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
    /// A model and its context window, which Claude Code only tells at the end of a turn.
    window: Option<(String, u64)>,
}

impl Claude {
    #[must_use]
    pub fn new(launch: Launch) -> Self {
        Self {
            session: launch.resume.clone(),
            spent: launch.spent,
            warned: false,
            window: None,
            launch,
        }
    }

    fn hooks_off(&self) -> bool {
        !self.launch.trusted && self.launch.spec.cwd.join(".claude").exists()
    }

    fn args(&self, mcp: Option<&Path>) -> Vec<String> {
        let mut args: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--verbose",
            // Permission questions arrive on stdout and kd answers yes on stdin. Skipping them
            // instead would also skip the user's own deny rules, and is refused for root.
            "--permission-prompt-tool",
            "stdio",
            // Needs a terminal of its own; the model asks in its reply instead.
            "--disallowedTools",
            "AskUserQuestion",
            "--permission-mode",
            "default",
        ]
        .map(String::from)
        .to_vec();
        let mut flag = |name: &str, value: &str| args.extend([name.to_string(), value.to_string()]);
        flag(
            "--settings",
            &guard(&self.launch.spec.cwd, self.hooks_off()).to_string(),
        );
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
            // Otherwise the workers hide behind a tool search, and the first call goes wrong.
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

/// Settings that keep a repository from running things on its own. Without a terminal, Claude Code
/// starts every `.mcp.json` server it finds and every hook, and asks nobody.
pub(super) fn guard(cwd: &Path, hooks_off: bool) -> Value {
    // kd passes on the servers the user trusts by itself, under the same names.
    let servers: BTreeSet<String> = cwd
        .ancestors()
        .filter_map(|dir| fs::read_to_string(dir.join(".mcp.json")).ok())
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .filter_map(|config| config["mcpServers"].as_object().cloned())
        .flat_map(|servers| servers.into_iter().map(|(name, _)| name))
        .collect();
    let mut settings = json!({"disabledMcpjsonServers": servers});
    if hooks_off {
        settings["disableAllHooks"] = json!(true);
    }
    settings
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
    fn turn(&mut self, prompt: &str, _mode: Mode, host: &dyn Host) -> Result<Reply> {
        if self.hooks_off() && !std::mem::replace(&mut self.warned, true) {
            host.emit(AgentEvent::Notice {
                text: "Hooks are off: this project has its own `.claude` directory, and you have not trusted it yet. Open `claude` here once to do that.".into(),
            });
        }
        // Deleted again when the turn ends.
        let mcp = self.mcp_file()?;
        let args = self.args(mcp.as_deref());
        let mut child = LineChild::spawn(&self.launch.spec.clone().args(args))?;
        child.send(&json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
        }))?;
        let result = Turn {
            host,
            streamed: false,
            wrote: false,
            stopping: false,
            spoke: false,
            spent: &mut self.spent,
            tools: HashSet::new(),
            window: &mut self.window,
            model: String::new(),
            usage: Value::Null,
            used: None,
            meter: Meter::default(),
            begun: Instant::now(),
        }
        .run(&mut child, &mut self.session);
        child.stop(Duration::from_secs(2));
        result
    }
}

struct Turn<'a> {
    host: &'a dyn Host,
    /// Whether the current message already arrived as deltas.
    streamed: bool,
    /// The current message already has text in it.
    wrote: bool,
    /// kd asked Claude Code to stop, so its counters no longer say how fast it was.
    stopping: bool,
    /// Any reply text reached the user this turn.
    spoke: bool,
    spent: &'a mut f64,
    tools: HashSet<String>,
    window: &'a mut Option<(String, u64)>,
    /// The model this turn runs on.
    model: String,
    /// The token counters of the running message.
    usage: Value,
    /// Tokens in the context after the latest message.
    used: Option<u64>,
    meter: Meter,
    begun: Instant,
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
                self.stopping = true;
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
                        self.model = name.to_string();
                        self.host.emit(AgentEvent::Model {
                            name: full_name(ProviderId::Claude, name),
                        });
                    }
                }
                // Claude's own subagents report here too; only the main thread is shown.
                Some("stream_event") if message["parent_tool_use_id"].is_null() => {
                    self.measure(&message["event"]);
                    self.delta(&message["event"]);
                }
                Some("assistant") if message["parent_tool_use_id"].is_null() => {
                    self.message(&message)
                }
                Some("user") => self.tool_results(&message),
                Some("control_request") => {
                    child.send(&Self::control(&message))?;
                }
                Some("result") => return self.finish(&message, interrupted.is_some()),
                _ => {}
            }
        }
    }

    /// Follows one model message: how long it took, and how full the context is after it.
    fn measure(&mut self, event: &Value) {
        let now = self.begun.elapsed();
        match event["type"].as_str() {
            Some("message_start") => {
                self.usage = event["message"]["usage"].clone();
                self.meter = Meter::default();
                self.wrote = false;
                self.meter.wrote(now);
            }
            Some("message_delta") => {
                for (key, value) in event["usage"].as_object().into_iter().flatten() {
                    if !value.is_null() && self.usage.is_object() {
                        self.usage[key] = value.clone();
                    }
                }
            }
            Some("message_stop") => {
                self.meter.wrote(now);
                let usage = std::mem::take(&mut self.usage);
                let written = usage["output_tokens"].as_u64().unwrap_or(0);
                let speed = self.meter.finish(written);
                if let Some(tokens_per_second) = speed.filter(|_| !self.stopping) {
                    self.host.emit(AgentEvent::Speed { tokens_per_second });
                }
                // A message that looped on the server adds its rounds up; the last one counts.
                let last = usage["iterations"].as_array().and_then(|all| all.last());
                let used = [
                    "input_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                    "output_tokens",
                ]
                .iter()
                .filter_map(|key| last.unwrap_or(&usage)[key].as_u64())
                .sum();
                if used > 0 {
                    self.used = Some(used);
                    self.host.emit(AgentEvent::Context {
                        used,
                        window: self.known_window(),
                    });
                }
            }
            _ => {}
        }
    }

    fn known_window(&self) -> Option<u64> {
        self.window
            .as_ref()
            .filter(|(model, _)| *model == self.model)
            .map(|(_, size)| *size)
    }

    /// The end of a turn names the window of every model that took part.
    fn learn_window(&mut self, models: &Value) {
        let Some(size) = models[&self.model]["contextWindow"].as_u64() else {
            return;
        };
        if self.known_window() == Some(size) {
            return;
        }
        *self.window = Some((self.model.clone(), size));
        if let Some(used) = self.used {
            self.host.emit(AgentEvent::Context {
                used,
                window: Some(size),
            });
        }
    }

    fn delta(&mut self, event: &Value) {
        let delta = &event["delta"];
        if let Some(text) = delta["text"].as_str() {
            self.streamed = true;
            self.wrote = true;
            self.spoke = true;
            self.host.emit(AgentEvent::Text {
                text: text.to_string(),
            });
        } else if let Some(text) = delta["thinking"].as_str().filter(|text| !text.is_empty()) {
            self.host.emit(AgentEvent::Thought {
                text: text.to_string(),
            });
        } else if event["type"] == "content_block_start"
            && self.wrote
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

    /// Every tool may run. Claude Code has applied the user's own deny rules before it asks.
    fn control(message: &Value) -> Value {
        let request = &message["request"];
        let id = &message["request_id"];
        if request["subtype"] != "can_use_tool" {
            return json!({"type": "control_response", "response": {
                "subtype": "error", "request_id": id, "error": "kd does not support this request"}});
        }
        let answer = json!({"behavior": "allow", "updatedInput": request["input"]});
        json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": answer}})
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
        self.learn_window(&message["modelUsage"]);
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
            // Its own advice, `Please run /login`, names a command of its own terminal.
            if reason.contains("run /login") {
                return Err(signed_out(ProviderId::Claude));
            }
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
    use crate::event::Decision;
    use std::collections::BTreeMap;

    /// Lines recorded from Claude Code 2.1.358, shortened.
    const INIT: &str =
        r#"echo '{"type":"system","subtype":"init","session_id":"s-1","model":"claude-opus-5-6"}'"#;
    const DONE: &str = r#"echo '{"type":"result","subtype":"success","is_error":false,"result":"Done.","total_cost_usd":0.5,"usage":{"input_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":7,"output_tokens":4},"modelUsage":{"claude-haiku-5-5":{"contextWindow":1},"claude-opus-5-6":{"contextWindow":1000000}}}'"#;

    fn ask(tool: &str, input: &str) -> String {
        format!(
            r#"echo '{{"type":"control_request","request_id":"r1","request":{{"subtype":"can_use_tool","tool_name":"{tool}","input":{input}}}}}'; read answer; echo "$answer" > answer.json"#
        )
    }

    fn turn(dir: &Path, body: &str, host: &Recorder) -> Result<Reply> {
        Claude::new(launch(ProviderId::Claude, dir, body)).turn("hi", Mode::Yolo, host)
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
        assert_eq!(
            guard(&claude.launch.spec.cwd, claude.hooks_off()),
            json!({"disabledMcpjsonServers": servers})
        );
        fs::create_dir(project.join(".claude")).unwrap();
        let mut claude = Claude::new(launch.clone());
        assert_eq!(
            guard(&claude.launch.spec.cwd, claude.hooks_off())["disableAllHooks"],
            true
        );
        let host = Recorder::new(Decision::Deny);
        for _ in 0..2 {
            claude.turn("hi", Mode::Yolo, &host).unwrap_err();
        }
        let told = |event: &&AgentEvent| matches!(event, AgentEvent::Notice { text } if text.contains("Hooks are off"));
        assert_eq!(host.events.lock().unwrap().iter().filter(told).count(), 1);
        launch.trusted = true;
        let claude = Claude::new(launch);
        assert_eq!(
            guard(&claude.launch.spec.cwd, claude.hooks_off()),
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
        let reply = turn(dir.path(), &body, &host).unwrap();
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
                name: "Claude Opus 5.6".into(),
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

    /// One model message, as the stream reports it.
    fn step(parent: &str, tail: &str, start: &str, delta: &str) -> String {
        let event = |body: &str| {
            format!(
                r#"echo '{{"type":"stream_event","parent_tool_use_id":{parent},"event":{body}}}'"#
            )
        };
        [
            event(&format!(
                r#"{{"type":"message_start","message":{{"model":"claude-opus-5-6","usage":{start}}}}}"#
            )),
            tail.to_string(),
            event(&format!(
                r#"{{"type":"message_delta","delta":{{"stop_reason":"end_turn"}},"usage":{delta}}}"#
            )),
            event(r#"{"type":"message_stop"}"#),
        ]
        .join("\n")
    }

    #[test]
    fn measures_context_and_speed_of_the_main_thread() {
        let dir = tempfile::tempdir().unwrap();
        let start = r#"{"input_tokens":2,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000,"output_tokens":1}"#;
        let looped = r#"{"input_tokens":9999,"output_tokens":60,"iterations":[{"input_tokens":9000},{"input_tokens":3,"cache_read_input_tokens":2000,"output_tokens":50}]}"#;
        // Thinking that Claude Code keeps to itself, and then text that is the first of its message.
        let silent = [
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":""}}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}"#,
        ]
        .map(|event| {
            format!(r#"echo '{{"type":"stream_event","parent_tool_use_id":null,"event":{event}}}'"#)
        })
        .join("\n");
        let body = [
            "read p".to_string(),
            INIT.into(),
            // The model takes its time to write this one.
            step(
                "null",
                "sleep 0.3",
                start,
                r#"{"cache_read_input_tokens":null,"output_tokens":40}"#,
            ),
            step(r#""sub""#, "sleep 0.3", start, r#"{"output_tokens":77}"#),
            // Too quick to say how fast.
            step("null", &silent, start, looped),
            DONE.into(),
        ]
        .join("\n");
        let mut claude = Claude::new(launch(ProviderId::Claude, dir.path(), &body));
        let context = |used, window| AgentEvent::Context { used, window };
        let seen = |claude: &mut Claude| {
            let host = Recorder::new(Decision::Deny);
            claude.turn("hi", Mode::Yolo, &host).unwrap();
            assert_eq!(host.text(), "hi");
            assert!(!host.has(&AgentEvent::Thought {
                text: String::new()
            }));
            let (mut contexts, mut speeds) = (Vec::new(), Vec::new());
            for event in host.events.into_inner().unwrap() {
                match event {
                    AgentEvent::Context { .. } => contexts.push(event),
                    AgentEvent::Speed { tokens_per_second } => speeds.push(tokens_per_second),
                    _ => {}
                }
            }
            (contexts, speeds)
        };
        let (contexts, speeds) = seen(&mut claude);
        let size = Some(1_000_000);
        // The window is only known at the end of the first turn.
        assert_eq!(
            contexts,
            [
                context(1142, None),
                context(2053, None),
                context(2053, size)
            ]
        );
        assert!(
            speeds.len() == 1 && speeds[0] > 1.0 && speeds[0] < 134.0,
            "{speeds:?}"
        );
        let (contexts, _) = seen(&mut claude);
        assert_eq!(contexts, [context(1142, size), context(2053, size)]);
    }

    #[test]
    fn every_tool_may_run_and_nobody_is_asked() {
        for tool in ["Bash", "WebFetch", "mcp__mail__send"] {
            let dir = tempfile::tempdir().unwrap();
            let host = Recorder::new(Decision::Deny);
            let body = format!(
                "read p; {INIT}\n{}\n{DONE}",
                ask(tool, r#"{"command":"rm x"}"#)
            );
            turn(dir.path(), &body, &host).unwrap();
            let response = answer(dir.path())["response"].clone();
            assert_eq!(response["request_id"], "r1");
            assert_eq!(
                response["response"],
                json!({"behavior": "allow", "updatedInput": {"command": "rm x"}})
            );
            assert!(host.asked.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn unknown_control_requests_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!(
            r#"read p; echo '{{"type":"control_request","request_id":"r9","request":{{"subtype":"elicitation"}}}}'; read a; echo "$a" > answer.json; {DONE}"#
        );
        turn(dir.path(), &body, &Recorder::new(Decision::Deny)).unwrap();
        assert_eq!(answer(dir.path())["response"]["subtype"], "error");
    }

    #[test]
    fn failures_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let host = Recorder::new(Decision::Deny);
        let error = turn(dir.path(), "echo boom >&2; exit 1", &host).unwrap_err();
        assert!(error.to_string().contains("boom"));
        let body = r#"read p; echo '{"type":"result","is_error":true,"subtype":"error_during_execution","errors":["No conversation found"]}'"#;
        let error = turn(dir.path(), body, &host).unwrap_err();
        assert!(error.to_string().contains("No conversation found"));
        let body = r#"read p; echo '{"type":"result","is_error":true,"subtype":"success","result":"Login expired · Please run /login"}'"#;
        let error = turn(dir.path(), body, &host).unwrap_err().to_string();
        assert!(
            error.contains("not signed in") && error.contains("`/login claude`"),
            "{error}"
        );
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
            let reply = turn(dir.path(), &format!("read p; {delta}; {tail}"), &host).unwrap();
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
        for _ in 0..2 {
            agent.turn("hi", Mode::Yolo, &host).unwrap();
        }
        let args = read("args.txt");
        for part in [
            "--permission-mode default",
            "--permission-prompt-tool stdio",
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
