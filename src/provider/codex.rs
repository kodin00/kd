//! Codex, through `codex app-server`: JSON-RPC over stdio, one process per conversation.
//!
//! The thread itself is opened read-only and every turn lifts that. Opening a thread with full
//! access makes Codex write `trust_level = "trusted"` for the project into the user's own config,
//! and from then on it starts whatever MCP servers and hooks the repository ships.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::{
    Agent, Host, Launch, Reply, describe,
    models::{full_name, name_of},
    signed_out,
    speed::Meter,
};
use crate::{
    config::{Mode, ProviderId},
    event::{AgentEvent, ModelInfo, Usage},
    mcp::catalog::{McpServer, Transport},
    process::{LineChild, Next, Spec},
};

/// How long Codex gets to confirm an interrupted turn. It takes a fraction of a second.
const INTERRUPT_GRACE: Duration = Duration::from_secs(2);

pub struct Codex {
    launch: Launch,
    thread: Option<String>,
    /// Codex reports totals for the whole thread. This much of them is accounted for.
    counted: Option<Usage>,
    live: Option<Server>,
}

/// A running `codex app-server`.
struct Server {
    child: LineChild,
    next_id: u64,
}

impl Server {
    fn start(spec: &Spec, host: &dyn Host) -> Result<Self> {
        let mut server = Self {
            child: LineChild::spawn(&spec.clone().args(["app-server"]))?,
            next_id: 0,
        };
        let client = json!({"name": "kd", "title": "kd", "version": env!("CARGO_PKG_VERSION")});
        server.request("initialize", &json!({"clientInfo": client}), host)?;
        server.child.send(&json!({"method": "initialized"}))?;
        let account = server.request("account/read", &json!({}), host)?;
        // Without this, a turn retries for a while and then fails with a bare HTTP 401. A model
        // provider of the user's own brings its own key and needs no account.
        if account["account"].is_null() && account["requiresOpenaiAuth"] == true {
            return Err(signed_out(ProviderId::Codex));
        }
        Ok(server)
    }

    fn send(&mut self, method: &str, params: &Value) -> Result<u64> {
        self.next_id += 1;
        let id = self.next_id;
        self.child
            .send(&json!({"id": id, "method": method, "params": params}))?;
        Ok(id)
    }

    /// Waits briefly for a message. Codex's own questions are answered on the way.
    fn next(&mut self) -> Result<Option<Value>> {
        let line = match self.child.next() {
            Next::Line(line) => line,
            Next::Idle => return Ok(None),
            Next::Closed => bail!("Codex stopped early.\n{}", self.child.stderr_tail()),
        };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            return Ok(None);
        };
        if let (Some(method), Some(id)) = (message["method"].as_str(), message.get("id")) {
            let mut reply = answer(method, &message["params"]);
            reply["id"] = id.clone();
            self.child.send(&reply)?;
            return Ok(None);
        }
        Ok(Some(message))
    }

    /// Asks for something outside a turn. Notifications that come in meanwhile are dropped.
    fn request(&mut self, method: &str, params: &Value, host: &dyn Host) -> Result<Value> {
        let id = self.send(method, params)?;
        loop {
            if host.cancelled() {
                bail!("cancelled");
            }
            if let Some(message) = self.next()?
                && message["id"] == id
            {
                return result_of(message);
            }
        }
    }
}

fn result_of(mut message: Value) -> Result<Value> {
    if let Some(error) = message.get("error") {
        bail!("Codex: {}", reason(error));
    }
    Ok(message["result"].take())
}

/// The readable part of an error. Codex passes on what the API sent, which may be JSON.
fn reason(error: &Value) -> String {
    let text = error["message"].as_str().unwrap_or("unknown error");
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|inner| Some(inner["error"]["message"].as_str()?.to_string()))
        .unwrap_or_else(|| text.to_string())
}

/// With full access Codex should not ask for permission. Should it do so anyway, the answer is yes.
fn answer(method: &str, params: &Value) -> Value {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({"result": {"decision": "accept"}})
        }
        "execCommandApproval" | "applyPatchApproval" => json!({"result": {"decision": "approved"}}),
        "item/permissions/requestApproval" => {
            json!({"result": {"permissions": params["permissions"]}})
        }
        // Permission to call a tool arrives in the same shape as an MCP server's own question.
        "mcpServer/elicitation/request"
            if params["_meta"]["codex_approval_kind"] == "mcp_tool_call" =>
        {
            json!({"result": {"action": "accept", "content": {}}})
        }
        "mcpServer/elicitation/request" => json!({"result": {"action": "decline"}}),
        "item/tool/requestUserInput" => json!({"result": {"answers": {}}}),
        _ => json!({"error": {"code": -32601, "message": "kd does not support this method"}}),
    }
}

/// The models Codex offers, its default first.
pub fn models(spec: &Spec, host: &dyn Host) -> Result<Vec<ModelInfo>> {
    let mut server = Server::start(spec, host)?;
    let mut models = Vec::new();
    let mut cursor = Value::Null;
    loop {
        let page = server.request("model/list", &json!({"cursor": cursor}), host)?;
        for model in page["data"].as_array().into_iter().flatten() {
            let Some(id) = model["model"].as_str() else {
                continue;
            };
            if model["hidden"] == true {
                continue;
            }
            let text = |key: &str| model[key].as_str().unwrap_or_default();
            let info = ModelInfo {
                provider: ProviderId::Codex,
                id: id.to_string(),
                name: name_of(ProviderId::Codex, id, text("displayName")),
                about: text("description").to_string(),
                efforts: model["supportedReasoningEfforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|effort| Some(effort["reasoningEffort"].as_str()?.to_string()))
                    .collect(),
            };
            let at = if model["isDefault"] == true {
                0
            } else {
                models.len()
            };
            models.insert(at, info);
        }
        cursor = page["nextCursor"].clone();
        if cursor.is_null() {
            return Ok(models);
        }
    }
}

impl Codex {
    #[must_use]
    pub fn new(launch: Launch) -> Self {
        Self {
            thread: launch.resume.clone(),
            counted: None,
            live: None,
            launch,
        }
    }

    /// Starts Codex and opens the thread. The second value says whether the thread is a new one.
    fn open(&mut self, host: &dyn Host) -> Result<(Server, bool)> {
        let (servers, env) = self.servers();
        let mut spec = self.launch.spec.clone();
        spec.env
            .extend(env.into_iter().map(|(key, value)| (key, Some(value))));
        let mut server = Server::start(&spec, host)?;
        let mut params = json!({
            "cwd": self.launch.spec.cwd,
            "approvalPolicy": "never",
            "sandbox": "read-only",
            "config": {"mcp_servers": servers},
        });
        if let Some(model) = &self.launch.model {
            params["model"] = json!(model);
        }
        let mut opened = None;
        if let Some(thread) = &self.thread {
            let mut params = params.clone();
            params["threadId"] = json!(thread);
            params["excludeTurns"] = json!(true);
            match server.request("thread/resume", &params, host) {
                Ok(result) => opened = Some(result),
                Err(error) if host.cancelled() => return Err(error),
                Err(error) => host.emit(AgentEvent::Notice {
                    text: format!("Codex could not continue its last session: {error}"),
                }),
            }
        }
        let fresh = opened.is_none();
        let result = match opened {
            Some(result) => result,
            None => server.request("thread/start", &params, host)?,
        };
        let thread = result["thread"]["id"]
            .as_str()
            .context("Codex did not name its session")?
            .to_string();
        host.emit(AgentEvent::Session {
            native_id: thread.clone(),
        });
        self.thread = Some(thread);
        if let Some(model) = result["model"].as_str() {
            host.emit(AgentEvent::Model {
                name: full_name(ProviderId::Codex, model),
            });
        }
        Ok((server, fresh))
    }

    /// The MCP servers to pass on, and the environment that carries HTTP header values. Settings
    /// end up in places kd does not control, so nothing secret is in them.
    fn servers(&self) -> (Map<String, Value>, Vec<(String, String)>) {
        let mut env = Vec::new();
        let mut servers: Map<String, Value> = self
            .launch
            .mcp
            .iter()
            .enumerate()
            .filter_map(|(index, server)| {
                Some((server.name.clone(), self.server(index, server, &mut env)?))
            })
            .collect();
        if let Some(socket) = &self.launch.socket {
            servers.insert(
                "kd".into(),
                json!({
                    "command": self.launch.kd,
                    "args": ["bridge", socket],
                    "default_tools_approval_mode": "approve",
                }),
            );
        }
        (servers, env)
    }

    /// Commands are started through `kd mcp exec`, which looks their secrets up by itself.
    fn server(
        &self,
        index: usize,
        server: &McpServer,
        env: &mut Vec<(String, String)>,
    ) -> Option<Value> {
        Some(match &server.transport {
            Transport::Stdio { .. } => json!({
                "command": self.launch.kd,
                "args": ["--dir", self.launch.project, "mcp", "exec", server.name],
            }),
            // Codex only speaks streamable HTTP.
            Transport::Http { .. } if server.sse => return None,
            // A URL with credentials in it has no safe way in.
            Transport::Http { url, .. } if url.contains(['?', '@']) => return None,
            Transport::Http { url, headers } => {
                let headers: Map<String, Value> = headers
                    .iter()
                    .enumerate()
                    .map(|(at, (name, value))| {
                        let variable = format!("KD_MCP_{index}_{at}");
                        env.push((variable.clone(), value.clone()));
                        (name.clone(), json!(variable))
                    })
                    .collect();
                json!({"url": url, "env_http_headers": headers})
            }
        })
    }

    fn images(&self) -> HashSet<PathBuf> {
        let Some(thread) = &self.thread else {
            return HashSet::new();
        };
        images_in(&self.launch.codex_home.join("generated_images").join(thread))
    }

    /// Runs one turn on an open thread.
    fn run(
        &mut self,
        server: &mut Server,
        prompt: &str,
        host: &dyn Host,
    ) -> Result<(Reply, Option<Value>)> {
        let thread = self.thread.clone().unwrap_or_default();
        let mut params = json!({
            "threadId": thread,
            "input": [{"type": "text", "text": prompt}],
            "approvalPolicy": "never",
            "sandboxPolicy": {"type": "dangerFullAccess"},
        });
        if let Some(effort) = &self.launch.effort {
            params["effort"] = json!(effort);
        }
        let request = server.send("turn/start", &params)?;
        let mut turn = Turn {
            host,
            id: None,
            text: String::new(),
            open: None,
            tools: HashSet::new(),
            usage: Usage::default(),
            counted: &mut self.counted,
            meter: Meter::default(),
            begun: Instant::now(),
        };
        let mut interrupted: Option<Instant> = None;
        let outcome = loop {
            match (interrupted, &turn.id) {
                (None, Some(id)) if host.cancelled() => {
                    server.send("turn/interrupt", &json!({"threadId": thread, "turnId": id}))?;
                    interrupted = Some(Instant::now());
                }
                (Some(at), _) if at.elapsed() > INTERRUPT_GRACE => bail!("cancelled"),
                _ => {}
            }
            let Some(message) = server.next()? else {
                continue;
            };
            if message["id"] == request {
                let started = result_of(message)?;
                turn.id = started["turn"]["id"].as_str().map(str::to_string);
            } else if message["params"]["threadId"] == thread
                && let Some(outcome) = turn.notice(&message)
            {
                break outcome;
            }
        };
        if turn.usage != Usage::default() {
            host.emit(AgentEvent::Usage { usage: turn.usage });
        }
        Ok((
            Reply {
                text: turn.text,
                cancelled: outcome["status"] == "interrupted",
                ..Reply::default()
            },
            (outcome["status"] == "failed").then(|| outcome["error"].clone()),
        ))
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

impl Agent for Codex {
    fn turn(&mut self, prompt: &str, _mode: Mode, host: &dyn Host) -> Result<Reply> {
        let cancelled = || Reply {
            cancelled: true,
            ..Reply::default()
        };
        let (mut server, fresh) = match self.live.take() {
            Some(server) => (server, false),
            None => match self.open(host) {
                Err(_) if host.cancelled() => return Ok(cancelled()),
                opened => opened?,
            },
        };
        // In the prompt, because `developerInstructions` would replace the user's own.
        let prompt = if fresh && !self.launch.instructions.is_empty() {
            format!(
                "{prompt}\n\n<kd_instructions>\n{}\n</kd_instructions>",
                self.launch.instructions
            )
        } else {
            prompt.to_string()
        };
        let before = self.images();
        let (mut reply, failure) = match self.run(&mut server, &prompt, host) {
            // The next turn starts Codex again and picks the thread up.
            Err(_) if host.cancelled() => (cancelled(), None),
            finished => {
                let finished = finished?;
                self.live = Some(server);
                finished
            }
        };
        reply.images = self.images().difference(&before).cloned().collect();
        reply.images.sort();
        match failure {
            Some(error) if error["codexErrorInfo"] == "unauthorized" => {
                Err(signed_out(ProviderId::Codex))
            }
            Some(error) => bail!("Codex: {}", reason(&error)),
            None => Ok(reply),
        }
    }
}

struct Turn<'a> {
    host: &'a dyn Host,
    /// Known once Codex accepted the turn.
    id: Option<String>,
    /// The latest message. Earlier ones were progress reports.
    text: String,
    /// The message or thought that is streaming in.
    open: Option<String>,
    /// Running tools.
    tools: HashSet<String>,
    usage: Usage,
    counted: &'a mut Option<Usage>,
    meter: Meter,
    begun: Instant,
}

impl Turn<'_> {
    /// Handles a notification of this thread. Returns the finished turn when it is over.
    fn notice(&mut self, message: &Value) -> Option<Value> {
        let params = &message["params"];
        let method = message["method"].as_str().unwrap_or_default();
        let ours = self.id.is_some() && params["turnId"].as_str() == self.id.as_deref();
        let now = message["emittedAtMs"]
            .as_u64()
            .map_or_else(|| self.begun.elapsed(), Duration::from_millis);
        match method {
            "turn/completed" if params["turn"]["id"].as_str() == self.id.as_deref() => {
                return Some(params["turn"].clone());
            }
            // Resuming repeats the counters of an earlier turn.
            "thread/tokenUsage/updated" => self.tokens(&params["tokenUsage"], ours),
            _ if !ours => {}
            "item/agentMessage/delta" => {
                self.meter.wrote(now);
                self.stream(&params["itemId"], &params["delta"], false);
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                self.meter.wrote(now);
                self.stream(&params["itemId"], &params["delta"], true);
            }
            "item/reasoning/summaryPartAdded" if params["summaryIndex"] != 0 => {
                self.stream(&params["itemId"], &json!("\n\n"), true);
            }
            "item/started" | "item/completed" => {
                self.item(&params["item"], method == "item/started", now);
            }
            "model/rerouted" => {
                if let Some(model) = params["toModel"].as_str() {
                    self.host.emit(AgentEvent::Model {
                        name: full_name(ProviderId::Codex, model),
                    });
                }
            }
            _ => {}
        }
        None
    }

    fn stream(&mut self, item: &Value, text: &Value, thought: bool) {
        let (Some(item), Some(text)) = (item.as_str(), text.as_str()) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let first = self.open.as_deref() != Some(item);
        if first {
            self.open = Some(item.to_string());
        }
        if thought {
            self.host.emit(AgentEvent::Thought { text: text.into() });
            return;
        }
        let gap = if first && !self.text.is_empty() {
            "\n\n"
        } else {
            ""
        };
        if first {
            self.text.clear();
        }
        self.text.push_str(text);
        self.host.emit(AgentEvent::Text {
            text: format!("{gap}{text}"),
        });
    }

    fn item(&mut self, item: &Value, started: bool, now: Duration) {
        let kind = item["type"].as_str().unwrap_or_default();
        if matches!(kind, "agentMessage" | "reasoning") {
            self.meter.wrote(now);
            // What did not stream arrives in one piece.
            if !started && self.open.as_deref() != item["id"].as_str() {
                let parts = |key: &str| {
                    let parts = item[key].as_array().into_iter().flatten();
                    parts
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n\n")
                };
                if kind == "agentMessage" {
                    self.stream(&item["id"], &item["text"], false);
                } else {
                    let summary = parts("summary");
                    let whole = if summary.is_empty() {
                        parts("content")
                    } else {
                        summary
                    };
                    self.stream(&item["id"], &json!(whole), true);
                }
            }
            if !started {
                self.open = None;
            }
            return;
        }
        let Some((name, detail)) = tool(item) else {
            return;
        };
        let id = item["id"].as_str().unwrap_or_default().to_string();
        if self.tools.insert(id.clone()) {
            self.meter.called_tool(now);
            self.host.emit(AgentEvent::ToolStart {
                id: id.clone(),
                name,
                detail,
            });
        }
        if !started {
            self.tools.remove(&id);
            let failed = matches!(item["status"].as_str(), Some("failed" | "declined"));
            self.host.emit(AgentEvent::ToolEnd {
                id,
                ok: !failed && item["error"].is_null(),
            });
        }
    }

    /// Codex counts after every model step: the whole thread, and that step.
    fn tokens(&mut self, usage: &Value, ours: bool) {
        let read = |which: &str| {
            let count = |key: &str| usage[which][key].as_u64().unwrap_or(0);
            let cached = count("cachedInputTokens");
            Usage {
                input_tokens: count("inputTokens").saturating_sub(cached),
                cached_tokens: cached,
                output_tokens: count("outputTokens"),
                cost_usd: None,
            }
        };
        let (total, last) = (read("total"), read("last"));
        let before = self.counted.replace(total);
        // The same count again, which an interrupted turn ends with.
        if before == Some(total) {
            return;
        }
        if let Some(used) = usage["last"]["totalTokens"].as_u64() {
            self.host.emit(AgentEvent::Context {
                used,
                window: usage["modelContextWindow"].as_u64(),
            });
        }
        if !ours {
            return;
        }
        self.usage.add(
            before
                .and_then(|before| difference(total, before))
                .unwrap_or(last),
        );
        if let Some(tokens_per_second) = self.meter.finish(last.output_tokens) {
            self.host.emit(AgentEvent::Speed { tokens_per_second });
        }
    }
}

/// What was added since `before`, or nothing when the counters went back.
fn difference(total: Usage, before: Usage) -> Option<Usage> {
    Some(Usage {
        input_tokens: total.input_tokens.checked_sub(before.input_tokens)?,
        cached_tokens: total.cached_tokens.checked_sub(before.cached_tokens)?,
        output_tokens: total.output_tokens.checked_sub(before.output_tokens)?,
        cost_usd: None,
    })
}

/// Name and detail of an item that is a tool call.
fn tool(item: &Value) -> Option<(String, String)> {
    let text = |key: &str| item[key].as_str().unwrap_or_default().to_string();
    Some(match item["type"].as_str()? {
        "commandExecution" => ("Run command".into(), text("command")),
        "fileChange" => {
            let paths: Vec<_> = item["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|change| change["path"].as_str())
                .collect();
            ("Edit files".into(), paths.join(", "))
        }
        "mcpToolCall" => (
            format!("{}.{}", text("server"), text("tool")),
            describe(&item["arguments"]),
        ),
        "dynamicToolCall" => (text("tool"), describe(&item["arguments"])),
        "webSearch" => ("Web search".into(), text("query")),
        "imageGeneration" => ("Generate image".into(), text("revisedPrompt")),
        "imageView" => ("View image".into(), text("path")),
        "collabAgentToolCall" => (text("tool"), text("prompt")),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Recorder, codex_note as note, codex_server, launch};
    use super::*;
    use crate::event::Decision;
    use std::collections::BTreeMap;

    fn item(stage: &str, body: &str) -> String {
        note(&format!("item/{stage}"), &format!(r#""item":{body}"#))
    }

    fn tokens(turn: &str, total: [u64; 3], last: [u64; 3]) -> String {
        let count = |[input, cached, output]: [u64; 3]| {
            format!(
                r#"{{"totalTokens":{},"inputTokens":{input},"cachedInputTokens":{cached},"cacheWriteInputTokens":0,"outputTokens":{output},"reasoningOutputTokens":0}}"#,
                input + output
            )
        };
        note(
            "thread/tokenUsage/updated",
            &format!(
                r#""tokenUsage":{{"total":{},"last":{},"modelContextWindow":475000}}"#,
                count(total),
                count(last)
            ),
        )
        .replace("turn-1", turn)
    }

    /// Codex whose turns run this shell code.
    fn codex(dir: &Path, turn: &str) -> Launch {
        launch(ProviderId::Codex, dir, &codex_server(turn))
    }

    fn sent(dir: &Path) -> Vec<Value> {
        fs::read_to_string(dir.join("project/codex.log"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn params(dir: &Path, method: &str) -> Value {
        sent(dir)
            .into_iter()
            .rfind(|message| message["method"] == method)
            .unwrap()["params"]
            .clone()
    }

    fn run(launch: Launch, host: &Recorder) -> Result<Reply> {
        Codex::new(launch).turn("hi", Mode::Yolo, host)
    }

    /// The order and shapes of a turn recorded from Codex 0.180.0.
    fn recorded() -> String {
        [
            item("started", r#"{"type":"userMessage","id":"u","content":[]}"#),
            item("started", r#"{"type":"reasoning","id":"rs1","summary":[],"content":[]}"#),
            note("item/reasoning/summaryPartAdded", r#""itemId":"rs1","summaryIndex":0"#),
            note("item/reasoning/summaryTextDelta", r#""itemId":"rs1","delta":"Think""#),
            note("item/reasoning/summaryTextDelta", r#""itemId":"rs1","delta":"ing""#),
            item("completed", r#"{"type":"reasoning","id":"rs1","summary":["Thinking"],"content":[]}"#),
            item("started", r#"{"type":"commandExecution","id":"c1","command":"ls","status":"inProgress"}"#),
            item("completed", r#"{"type":"commandExecution","id":"c1","command":"ls","status":"completed","exitCode":0}"#),
            tokens("turn-1", [100, 40, 50], [100, 40, 50]),
            item("started", r#"{"type":"mcpToolCall","id":"c2","server":"kd","tool":"crew","status":"inProgress","arguments":{},"error":null}"#),
            item("completed", r#"{"type":"mcpToolCall","id":"c2","server":"kd","tool":"crew","status":"failed","arguments":{},"error":{"message":"x"}}"#),
            item("completed", r#"{"type":"fileChange","id":"c3","changes":[{"path":"a.rs"},{"path":"b.rs"}],"status":"declined"}"#),
            item("started", r#"{"type":"agentMessage","id":"m1","text":""}"#),
            note("item/agentMessage/delta", r#""itemId":"m1","delta":"on""#),
            note("item/agentMessage/delta", r#""itemId":"m1","delta":"e""#),
            item("completed", r#"{"type":"agentMessage","id":"m1","text":"one"}"#),
            item("completed", r#"{"type":"agentMessage","id":"m2","text":"two"}"#),
            tokens("turn-1", [300, 80, 100], [200, 40, 50]),
        ]
        .join("\n")
    }

    #[test]
    fn a_turn_streams_items_and_collects_images() {
        let dir = tempfile::tempdir().unwrap();
        let images = dir.path().join("codex/generated_images/x-1");
        let mut launch = codex(
            dir.path(),
            &format!(
                "{}\nmkdir -p {1}; echo x > {1}/cat.png",
                recorded(),
                images.display()
            ),
        );
        launch.instructions = "draw".into();
        launch.model = Some("gpt-5.5".into());
        launch.effort = Some("low".into());
        let mut agent = Codex::new(launch);
        let host = Recorder::new(Decision::Deny);
        let reply = agent.turn("a cat", Mode::Yolo, &host).unwrap();
        assert_eq!(
            (reply.text.as_str(), host.text().as_str()),
            ("two", "one\n\ntwo")
        );
        assert!(reply.images[0].ends_with("cat.png"));
        let start = |id: &str, name: &str, detail: &str| AgentEvent::ToolStart {
            id: id.into(),
            name: name.into(),
            detail: detail.into(),
        };
        let end = |id: &str, ok| AgentEvent::ToolEnd { id: id.into(), ok };
        for event in [
            AgentEvent::Session {
                native_id: "x-1".into(),
            },
            AgentEvent::Model {
                name: "GPT-6.2-Sol".into(),
            },
            AgentEvent::Thought {
                text: "Think".into(),
            },
            start("c1", "Run command", "ls"),
            end("c1", true),
            start("c2", "kd.crew", ""),
            end("c2", false),
            start("c3", "Edit files", "a.rs, b.rs"),
            end("c3", false),
            AgentEvent::Context {
                used: 250,
                window: Some(475_000),
            },
            AgentEvent::Usage {
                usage: Usage {
                    input_tokens: 220,
                    cached_tokens: 80,
                    output_tokens: 100,
                    cost_usd: None,
                },
            },
        ] {
            assert!(host.has(&event), "{event:?}");
        }
        assert!(host.asked.lock().unwrap().is_empty());
        let opened = params(dir.path(), "thread/start");
        assert_eq!(opened["model"], "gpt-5.5");
        assert_eq!(opened["approvalPolicy"], "never");
        let turn = params(dir.path(), "turn/start");
        assert_eq!(turn["effort"], "low");
        assert!(turn["input"][0]["text"].as_str().unwrap().contains("draw"));
        // The same process again: no old images, no second briefing.
        let host = Recorder::new(Decision::Deny);
        let reply = agent.turn("more", Mode::Yolo, &host).unwrap();
        assert!(reply.images.is_empty());
        let turn = params(dir.path(), "turn/start");
        assert_eq!(turn["input"][0]["text"], "more");
        assert_eq!(
            sent(dir.path())
                .iter()
                .filter(|message| message["method"] == "initialize")
                .count(),
            1
        );
    }

    /// Codex trusts a project for good when a thread in it is opened with full access.
    #[test]
    fn full_access_never_makes_codex_trust_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        for resume in [None, Some("x-1".to_string())] {
            let mut launch = codex(dir.path(), ":");
            launch.resume = resume;
            run(launch, &Recorder::new(Decision::Deny)).unwrap();
        }
        for method in ["thread/start", "thread/resume"] {
            assert_eq!(params(dir.path(), method)["sandbox"], "read-only");
        }
        assert_eq!(
            params(dir.path(), "turn/start")["sandboxPolicy"]["type"],
            "dangerFullAccess"
        );
        let args = fs::read_to_string(dir.path().join("project/codex.args")).unwrap();
        assert_eq!(args, "app-server\napp-server\n");
    }

    #[test]
    fn a_resumed_thread_counts_only_what_is_new() {
        let dir = tempfile::tempdir().unwrap();
        let usage = |turn: &str| {
            let mut launch = codex(dir.path(), turn);
            launch.resume = Some("x-1".into());
            launch.model = Some("gpt-6.3-astra".into());
            let host = Recorder::new(Decision::Deny);
            run(launch, &host).unwrap();
            let events = host.events.into_inner().unwrap();
            let usages: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::Usage { usage } => Some(usage.output_tokens),
                    _ => None,
                })
                .collect();
            (usages, events)
        };
        // Codex repeats the old counters, which also say how full the context is.
        let old = tokens("turn-0", [500, 0, 70], [400, 0, 20]);
        let new = tokens("turn-1", [900, 0, 100], [400, 0, 30]);
        let (usages, events) = usage(&format!("{old}\n{new}\n{new}"));
        assert_eq!(usages, [30]);
        assert!(events.contains(&AgentEvent::Context {
            used: 420,
            window: Some(475_000)
        }));
        // It did not repeat them, or started counting again.
        assert_eq!(usage(&new).0, [30]);
        let (usages, _) = usage(&format!(
            "{old}\n{}",
            tokens("turn-1", [5, 0, 9], [5, 0, 9])
        ));
        assert_eq!(usages, [9]);
        assert_eq!(usage(&old).0, [] as [u64; 0]);
        assert_eq!(params(dir.path(), "thread/resume")["threadId"], "x-1");
        assert_eq!(
            params(dir.path(), "thread/resume")["model"],
            "gpt-6.3-astra"
        );
    }

    #[test]
    fn a_lost_thread_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let body = codex_server(":").replace(
            r#"*'"method":"thread/resume"'*)"#,
            r#"*'"method":"thread/resume"'*) say '{"id":'$id',"error":{"code":-32600,"message":"no rollout found"}}' ;; never)"#,
        );
        let mut launch = launch(ProviderId::Codex, dir.path(), &body);
        launch.resume = Some("x-0".into());
        launch.instructions = "be kind".into();
        let host = Recorder::new(Decision::Deny);
        run(launch, &host).unwrap();
        assert!(host.events.lock().unwrap().iter().any(
            |event| matches!(event, AgentEvent::Notice { text } if text.contains("no rollout"))
        ));
        let turn = params(dir.path(), "turn/start");
        assert!(turn["input"][0]["text"].as_str().unwrap().contains("kind"));
    }

    #[test]
    fn speed_uses_the_clock_of_codex() {
        let dir = tempfile::tempdir().unwrap();
        let at = |ms: u64, line: &str| {
            line.replace(r#"{"method""#, &format!(r#"{{"emittedAtMs":{ms},"method""#))
        };
        let delta = note("item/agentMessage/delta", r#""itemId":"m","delta":"a""#);
        let call = item(
            "started",
            r#"{"type":"commandExecution","id":"c","command":"make"}"#,
        );
        let done = item(
            "completed",
            r#"{"type":"commandExecution","id":"c","command":"make","status":"completed"}"#,
        );
        let turn = [
            at(1_000, &delta),
            at(1_200, &delta),
            at(1_500, &call),
            at(9_000, &done),
            at(9_001, &tokens("turn-1", [1, 0, 100], [1, 0, 100])),
            // A step nobody saw the start of.
            at(9_500, &call),
            at(9_900, &done),
            at(9_901, &tokens("turn-1", [2, 0, 200], [1, 0, 100])),
        ]
        .join("\n");
        let host = Recorder::new(Decision::Deny);
        run(codex(dir.path(), &turn), &host).unwrap();
        let speeds: Vec<_> = host
            .events
            .into_inner()
            .unwrap()
            .into_iter()
            .filter(|event| matches!(event, AgentEvent::Speed { .. }))
            .collect();
        assert_eq!(
            speeds,
            [AgentEvent::Speed {
                tokens_per_second: 200.0
            }]
        );
    }

    #[test]
    fn mcp_secrets_stay_out_of_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut launch = codex(dir.path(), "env | grep KD_MCP > env.txt");
        let http = |name: &str, url: &str, sse| McpServer {
            name: name.into(),
            transport: Transport::Http {
                url: url.into(),
                headers: BTreeMap::from([("Authorization".into(), "sssh-h".into())]),
            },
            source: "claude".into(),
            trusted: true,
            sse,
        };
        launch.socket = Some("/run/kd.sock".into());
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
            http("web", "https://x.test/mcp", false),
            http("leaky", "https://x.test/mcp?key=sssh-u", false),
            http("old", "https://x.test/sse", true),
        ];
        let project = launch.project.clone();
        run(launch, &Recorder::new(Decision::Deny)).unwrap();
        let read = |name: &str| fs::read_to_string(project.join(name)).unwrap();
        assert!(!read("codex.log").contains("sssh") && !read("codex.args").contains("sssh"));
        assert_eq!(read("env.txt").trim(), "KD_MCP_1_0=sssh-h");
        assert_eq!(
            params(dir.path(), "thread/start")["config"]["mcp_servers"],
            json!({
                "gh": {"command": "/opt/kd", "args": ["--dir", project, "mcp", "exec", "gh"]},
                "web": {"url": "https://x.test/mcp", "env_http_headers": {"Authorization": "KD_MCP_1_0"}},
                "kd": {
                    "command": "/opt/kd",
                    "args": ["bridge", "/run/kd.sock"],
                    "default_tools_approval_mode": "approve",
                },
            })
        );
    }

    #[test]
    fn questions_get_a_yes_where_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let ask = |method: &str, params: &str| {
            format!(
                r#"say '{{"id":"q","method":"{method}","params":{params}}}'; read -r line; printf '%s\n' "$line" >> codex.log"#
            )
        };
        let turn = [
            ask("item/commandExecution/requestApproval", "{}"),
            ask("applyPatchApproval", "{}"),
            ask(
                "item/permissions/requestApproval",
                r#"{"permissions":{"network":{"enabled":true}}}"#,
            ),
            ask(
                "mcpServer/elicitation/request",
                r#"{"_meta":{"codex_approval_kind":"mcp_tool_call"}}"#,
            ),
            ask("mcpServer/elicitation/request", "{}"),
            ask("item/tool/requestUserInput", "{}"),
            ask("attestation/generate", "{}"),
        ]
        .join("\n");
        let host = Recorder::new(Decision::Deny);
        run(codex(dir.path(), &turn), &host).unwrap();
        let answers: Vec<_> = sent(dir.path())
            .into_iter()
            .filter(|message| message["id"] == "q")
            .map(|message| {
                if message["result"].is_null() {
                    message["error"]["code"].clone()
                } else {
                    message["result"].clone()
                }
            })
            .collect();
        assert_eq!(
            answers,
            [
                json!({"decision": "accept"}),
                json!({"decision": "approved"}),
                json!({"permissions": {"network": {"enabled": true}}}),
                json!({"action": "accept", "content": {}}),
                json!({"action": "decline"}),
                json!({"answers": {}}),
                json!(-32601),
            ]
        );
        assert!(host.asked.lock().unwrap().is_empty());
    }

    /// Ends the turn by itself, the way Codex reports a failed one.
    fn fail(error: &str) -> String {
        format!(
            "{}; continue",
            note(
                "turn/completed",
                &format!(r#""turn":{{"id":"turn-1","status":"failed","error":{error}}}"#)
            )
        )
    }

    #[test]
    fn failures_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let host = Recorder::new(Decision::Deny);
        let explain = |launch: Launch| run(launch, &host).unwrap_err().to_string();
        let retry = note(
            "error",
            r#""willRetry":true,"error":{"message":"Reconnecting... 1/5"}"#,
        );
        let quota = fail(
            r#"{"message":"{\"error\":{\"message\":\"no quota\"}}","codexErrorInfo":"other"}"#,
        );
        assert_eq!(
            explain(codex(dir.path(), &format!("{retry}\n{quota}"))),
            "Codex: no quota"
        );
        let expired = fail(r#"{"message":"401","codexErrorInfo":"unauthorized"}"#);
        let account = codex_server(":").replace(r#"{"type":"chatgpt"}"#, "null");
        for launch in [
            codex(dir.path(), &expired),
            launch(ProviderId::Codex, dir.path(), &account),
        ] {
            let error = explain(launch);
            assert!(
                error.contains("not signed in") && error.contains("`/login codex`"),
                "{error}"
            );
        }
        let gone = explain(codex(dir.path(), "echo boom >&2; exit 1"));
        assert!(gone.contains("boom"), "{gone}");
        let refused = codex_server(":").replace(
            r#""result":{"turn":{"id":"turn-1"}}"#,
            r#""error":{"message":"bad effort"}"#,
        );
        let refused = explain(launch(ProviderId::Codex, dir.path(), &refused));
        assert_eq!(refused, "Codex: bad effort");
    }

    #[test]
    fn interrupting_keeps_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let delta = note(
            "item/agentMessage/delta",
            r#""itemId":"m","delta":"stop here""#,
        );
        let stopped = note(
            "turn/completed",
            r#""turn":{"id":"turn-1","status":"interrupted","error":null}"#,
        );
        let turn = format!(
            "{delta}\nread -r line; printf '%s\\n' \"$line\" >> codex.log\n{stopped}; continue"
        );
        let mut host = Recorder::new(Decision::Deny);
        host.cancel_on = Some("stop here");
        let mut agent = Codex::new(codex(dir.path(), &turn));
        let reply = agent.turn("hi", Mode::Yolo, &host).unwrap();
        assert!(reply.cancelled && agent.live.is_some());
        assert_eq!(reply.text, "stop here");
        assert_eq!(
            params(dir.path(), "turn/interrupt"),
            json!({"threadId": "x-1", "turnId": "turn-1"})
        );
        // Cancelled before the thread even opened.
        let mut agent = Codex::new(launch(ProviderId::Codex, dir.path(), "sleep 30"));
        assert!(agent.turn("hi", Mode::Yolo, &host).unwrap().cancelled);
    }

    #[test]
    fn a_rerouted_model_and_raw_reasoning_are_shown() {
        let dir = tempfile::tempdir().unwrap();
        let turn = [
            note(
                "model/rerouted",
                r#""fromModel":"gpt-6.3-astra","toModel":"gpt-6.1-sol""#,
            ),
            item(
                "completed",
                r#"{"type":"reasoning","id":"a","summary":["x","y"],"content":["z"]}"#,
            ),
            item(
                "completed",
                r#"{"type":"reasoning","id":"b","summary":[],"content":["raw"]}"#,
            ),
            item(
                "completed",
                r#"{"type":"reasoning","id":"c","summary":[],"content":[]}"#,
            ),
            // Another agent's thread, and a turn that is over.
            note(
                "item/agentMessage/delta",
                r#""itemId":"s","delta":"hidden""#,
            )
            .replace("x-1", "x-2"),
            note("item/agentMessage/delta", r#""itemId":"s","delta":"late""#)
                .replace("turn-1", "turn-0"),
        ]
        .join("\n");
        let host = Recorder::new(Decision::Deny);
        run(codex(dir.path(), &turn), &host).unwrap();
        for event in [
            AgentEvent::Model {
                name: "GPT-6.1-Sol".into(),
            },
            AgentEvent::Thought {
                text: "x\n\ny".into(),
            },
            AgentEvent::Thought { text: "raw".into() },
        ] {
            assert!(host.has(&event), "{event:?}");
        }
        assert_eq!(host.text(), "");
    }

    #[test]
    fn every_kind_of_tool_has_a_name() {
        for (item, name, detail) in [
            (
                json!({"type": "webSearch", "query": "rust"}),
                "Web search",
                "rust",
            ),
            (
                json!({"type": "imageView", "path": "/a.png"}),
                "View image",
                "/a.png",
            ),
            (
                json!({"type": "imageGeneration", "revisedPrompt": "a cat"}),
                "Generate image",
                "a cat",
            ),
            (
                json!({"type": "dynamicToolCall", "tool": "t", "arguments": {"path": "x"}}),
                "t",
                "x",
            ),
            (
                json!({"type": "collabAgentToolCall", "tool": "spawnAgent", "prompt": "go"}),
                "spawnAgent",
                "go",
            ),
        ] {
            assert_eq!(tool(&item), Some((name.into(), detail.into())));
        }
        assert_eq!(tool(&json!({"type": "contextCompaction"})), None);
    }
}
