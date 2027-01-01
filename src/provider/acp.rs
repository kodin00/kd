//! Antigravity (`agy acp`) and Kiro (`kiro-cli acp`), through the Agent Client Protocol.
//!
//! ACP is JSON-RPC 2.0 over stdio, one message per line. The launch arguments, session options and
//! sign-in signals follow T3 Code's drivers.

use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Agent, Host, Launch, Reply, describe, policy};
use crate::{
    config::{Mode, ProviderId},
    event::{AgentEvent, Decision, PermissionRequest, ToolKind, Usage},
    mcp::catalog::{McpServer, Transport},
    process::{LineChild, Next},
};

/// How long an agent gets to confirm a cancelled turn.
const CANCEL_GRACE: Duration = Duration::from_secs(5);
/// Signed-out `agy` prints this instead of answering.
const AGY_SIGN_IN: &str = "Open the following link to authenticate";

pub struct Acp {
    launch: Launch,
    session: Option<String>,
    live: Option<Connection>,
}

struct Connection {
    child: LineChild,
    next_id: u64,
    session: String,
    /// `configOptions` as last advertised.
    options: Vec<Value>,
    /// Instructions still have to ride along with the first prompt.
    fresh: bool,
}

/// An incoming message while kd waits for something.
enum Incoming {
    Response(Result<Value>),
    Handled,
}

/// Where updates go. Replayed history is dropped.
struct Sink<'a> {
    host: &'a dyn Host,
    mode: Mode,
    provider: ProviderId,
    project: PathBuf,
    replaying: bool,
    text: String,
    /// Running tools: id to (kind, paths, detail).
    tools: HashMap<String, (ToolKind, Vec<PathBuf>, String)>,
}

impl Acp {
    #[must_use]
    pub fn new(launch: Launch) -> Self {
        Self {
            session: launch.resume.clone(),
            launch,
            live: None,
        }
    }

    fn provider_args(&self) -> &'static [&'static str] {
        match self.launch.provider {
            // `--auth-method=cli` keeps access tokens inside Kiro. A trusted workspace would start
            // the repository's own hooks and MCP servers; kd passes on the ones the user trusts.
            ProviderId::Kiro => &[
                "acp",
                "--agent-engine=v3",
                "--auth-method=cli",
                "--workspace-trust=untrusted",
            ],
            _ => &["acp"],
        }
    }

    fn sink<'a>(&self, host: &'a dyn Host, mode: Mode) -> Sink<'a> {
        Sink {
            host,
            mode,
            provider: self.launch.provider,
            project: self.launch.spec.cwd.clone(),
            replaying: false,
            text: String::new(),
            tools: HashMap::new(),
        }
    }

    fn open(&mut self, host: &dyn Host, mode: Mode) -> Result<Connection> {
        let mut spec = self.launch.spec.clone().args(self.provider_args());
        if self.launch.provider == ProviderId::Antigravity {
            // A turn must never pop up a browser. `true` is a browser that does nothing.
            spec.env.insert("BROWSER".into(), Some("true".into()));
        }
        let mut connection = Connection {
            child: LineChild::spawn(&spec)?,
            next_id: 0,
            session: String::new(),
            options: Vec::new(),
            fresh: true,
        };
        let mut sink = self.sink(host, mode);
        connection.handshake(self.launch.provider, &mut sink)?;
        let servers = json!({
            "cwd": self.launch.spec.cwd,
            "mcpServers": self.launch.servers(),
        });
        let mut opened = None;
        if let Some(id) = &self.session {
            let mut params = servers.clone();
            params["sessionId"] = json!(id);
            sink.replaying = true;
            match connection.request("session/load", &params, &mut sink) {
                Ok(result) => opened = Some((id.clone(), result)),
                Err(error) => host.emit(AgentEvent::Notice {
                    text: format!(
                        "{} could not continue its last session: {error}",
                        self.launch.provider.label()
                    ),
                }),
            }
            sink.replaying = false;
        }
        connection.fresh = opened.is_none();
        let (id, result) = match opened {
            Some(opened) => opened,
            None => {
                let result = connection.request("session/new", &servers, &mut sink)?;
                let id = result["sessionId"]
                    .as_str()
                    .context("the agent did not name its session")?;
                (id.to_string(), result)
            }
        };
        connection.session.clone_from(&id);
        connection.learn(&result);
        host.emit(AgentEvent::Session {
            native_id: id.clone(),
        });
        self.session = Some(id);
        connection.choose(&self.launch, &mut sink)?;
        Ok(connection)
    }

    /// Starts the agent and checks that it accepts the saved sign-in.
    pub fn verify(&mut self, host: &dyn Host) -> Result<()> {
        self.open(host, Mode::Plan).map(drop)
    }
}

impl Launch {
    fn servers(&self) -> Vec<Value> {
        let bridge = self.socket.iter().map(|socket| {
            json!({"name": "kd", "command": self.kd, "args": ["bridge", socket], "env": []})
        });
        bridge.chain(self.mcp.iter().map(definition)).collect()
    }
}

fn definition(server: &McpServer) -> Value {
    let pairs = |map: &std::collections::BTreeMap<String, String>| -> Vec<Value> {
        map.iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect()
    };
    match &server.transport {
        Transport::Stdio { command, args, env } => {
            json!({"name": server.name, "command": command, "args": args, "env": pairs(env)})
        }
        Transport::Http { url, headers } => {
            let kind = if server.sse { "sse" } else { "http" };
            json!({"type": kind, "name": server.name, "url": url, "headers": pairs(headers)})
        }
    }
}

impl Agent for Acp {
    fn turn(&mut self, prompt: &str, mode: Mode, host: &dyn Host) -> Result<Reply> {
        let mut connection = match self.live.take() {
            Some(connection) => connection,
            None => self.open(host, mode)?,
        };
        let mut sink = self.sink(host, mode);
        connection.apply_mode(self.launch.provider, mode, &mut sink)?;
        // The request goes first: Antigravity's compaction keeps only the start of a message.
        let prompt = if std::mem::take(&mut connection.fresh)
            && !self.launch.instructions.is_empty()
        {
            format!(
                "<user_request>\n{prompt}\n</user_request>\n\n<kd_instructions>\n{}\n</kd_instructions>",
                self.launch.instructions
            )
        } else {
            prompt.to_string()
        };
        let params = json!({
            "sessionId": connection.session,
            "prompt": [{"type": "text", "text": prompt}],
        });
        let result = connection.request("session/prompt", &params, &mut sink);
        if host.cancelled() {
            if result.is_ok() {
                self.live = Some(connection);
            }
            return Ok(Reply {
                text: sink.text,
                cancelled: true,
                ..Reply::default()
            });
        }
        let result = result?;
        self.live = Some(connection);
        let count = |key: &str| result["usage"][key].as_u64().unwrap_or(0);
        let usage = Usage {
            input_tokens: count("inputTokens")
                .saturating_sub(count("cachedReadTokens") + count("cacheReadTokens")),
            output_tokens: count("outputTokens"),
            cached_tokens: count("cachedReadTokens") + count("cacheReadTokens"),
            cost_usd: None,
        };
        if usage != Usage::default() {
            host.emit(AgentEvent::Usage { usage });
        }
        match result["stopReason"].as_str() {
            Some("refusal") => bail!("{} refused this request", self.launch.provider.label()),
            Some("max_tokens" | "max_turn_requests") => {
                host.emit(AgentEvent::Notice {
                    text: "The agent hit its limit before it finished.".into(),
                });
            }
            _ => {}
        }
        Ok(Reply {
            text: sink.text,
            ..Reply::default()
        })
    }
}

impl Connection {
    fn handshake(&mut self, provider: ProviderId, sink: &mut Sink<'_>) -> Result<()> {
        let client =
            json!({"name": "kd", "title": "KerjainDong", "version": env!("CARGO_PKG_VERSION")});
        let abilities =
            json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false});
        // Both the v1 and the v2 field names: agents answer with the version they speak.
        let hello = json!({
            "protocolVersion": 2,
            "clientInfo": client, "info": client,
            "clientCapabilities": abilities, "capabilities": abilities,
        });
        let result = self.request("initialize", &hello, sink)?;
        if provider == ProviderId::Antigravity {
            let methods = result["authMethods"].as_array();
            let personal = "oauth-personal";
            if methods.is_none_or(|all| all.iter().any(|method| method["id"] == personal)) {
                self.request("authenticate", &json!({"methodId": personal}), sink)?;
            }
        }
        Ok(())
    }

    fn learn(&mut self, message: &Value) {
        if let Some(options) = message["configOptions"].as_array() {
            self.options.clone_from(options);
        }
    }

    fn option(&self, id: &str) -> Option<&Value> {
        self.options.iter().find(|option| option["id"] == id)
    }

    fn set(&mut self, id: &str, value: &str, sink: &mut Sink<'_>) -> Result<()> {
        let params = json!({"sessionId": self.session, "configId": id, "value": value});
        let result = self.request("session/set_config_option", &params, sink)?;
        self.learn(&result);
        Ok(())
    }

    /// Picks the model and effort the seat asks for.
    fn choose(&mut self, launch: &Launch, sink: &mut Sink<'_>) -> Result<()> {
        if let Some(wanted) = &launch.model {
            let option = self.option("model").with_context(|| {
                format!(
                    "{} does not offer a model choice here",
                    launch.provider.label()
                )
            })?;
            let (value, _) = pick(option, wanted).with_context(|| {
                let names: Vec<_> = choices(option)
                    .into_iter()
                    .map(|(value, _)| value)
                    .collect();
                format!(
                    "{} has no model like `{wanted}`. It offers: {}",
                    launch.provider.label(),
                    names.join(", ")
                )
            })?;
            self.set("model", &value, sink)?;
        }
        if let Some(effort) = &launch.effort {
            let option = self.options.iter().find(|option| {
                option["category"] == "thought_level" || option["id"] == "effortLevel"
            });
            match option.and_then(|option| {
                Some((option["id"].as_str()?.to_string(), pick(option, effort)?.0))
            }) {
                Some((id, value)) => self.set(&id, &value, sink)?,
                None => sink.host.emit(AgentEvent::Notice {
                    text: format!("This model has no `{effort}` effort. Using its default."),
                }),
            }
        }
        let current = self.option("model").and_then(|option| {
            let value = option["currentValue"].as_str()?;
            let name = choices(option)
                .into_iter()
                .find(|(id, _)| id == value)
                .map(|(_, name)| name);
            Some(name.unwrap_or_else(|| value.to_string()))
        });
        if let Some(name) = current {
            sink.host.emit(AgentEvent::Model { name });
        }
        Ok(())
    }

    /// Kiro starts every session on autopilot, so anything but YOLO has to switch that off first.
    fn apply_mode(&mut self, provider: ProviderId, mode: Mode, sink: &mut Sink<'_>) -> Result<()> {
        if provider == ProviderId::Kiro {
            let value = if mode == Mode::Yolo { "on" } else { "off" };
            return self.set("autopilot", value, sink).with_context(|| {
                format!("Kiro did not accept {mode} mode, so kd will not run it")
            });
        }
        // agy asks before acting in `default`; kd answers from its own mode.
        let asks = self.option("mode").is_none_or(|option| {
            option["currentValue"] == "default"
                || !choices(option).iter().any(|(value, _)| value == "default")
        });
        if asks {
            Ok(())
        } else {
            self.set("mode", "default", sink)
        }
    }

    fn request(&mut self, method: &str, params: &Value, sink: &mut Sink<'_>) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.child
            .send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let mut cancelled: Option<Instant> = None;
        loop {
            if sink.host.cancelled() {
                match cancelled {
                    None => {
                        cancelled = Some(Instant::now());
                        let params = json!({"sessionId": self.session});
                        // Only a prompt can be cancelled; anything else is abandoned right away.
                        if method != "session/prompt"
                            || self.child.send(&json!({"jsonrpc": "2.0", "method": "session/cancel", "params": params})).is_err()
                        {
                            bail!("cancelled");
                        }
                    }
                    Some(at) if at.elapsed() > CANCEL_GRACE => bail!("cancelled"),
                    Some(_) => {}
                }
            }
            match self.child.next() {
                Next::Idle => {}
                Next::Closed => {
                    let why = self.child.stderr_tail();
                    bail!("{} stopped during {method}.\n{why}", sink.provider.label());
                }
                Next::Line(line) => {
                    if line.starts_with(AGY_SIGN_IN) {
                        return Err(signed_out(sink.provider));
                    }
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Incoming::Response(result) = self.receive(&message, id, sink)? {
                        return result;
                    }
                }
            }
        }
    }

    fn receive(
        &mut self,
        message: &Value,
        waiting_for: u64,
        sink: &mut Sink<'_>,
    ) -> Result<Incoming> {
        let params = &message["params"];
        match (message["method"].as_str(), message.get("id")) {
            (None, Some(id)) if *id == waiting_for => {
                let error = &message["error"];
                return Ok(Incoming::Response(if error.is_null() {
                    Ok(message["result"].clone())
                } else if error["code"] == -32000
                    || error["message"]
                        .as_str()
                        .is_some_and(|m| m.starts_with("No browser is available"))
                {
                    Err(signed_out(sink.provider))
                } else {
                    Err(anyhow::anyhow!(
                        "{}: {}",
                        sink.provider.label(),
                        error["message"].as_str().unwrap_or("unknown error")
                    ))
                }));
            }
            (Some("session/update"), _) => {
                self.learn(&params["update"]);
                sink.update(&params["update"]);
            }
            (Some(method), Some(id)) => {
                let answer = match method {
                    "session/request_permission" => {
                        json!({"result": {"outcome": sink.permission(params)}})
                    }
                    "elicitation/create" => json!({"result": {"action": "decline"}}),
                    _ => {
                        json!({"error": {"code": -32601, "message": "kd does not support this method"}})
                    }
                };
                let mut reply = json!({"jsonrpc": "2.0", "id": id});
                for (key, value) in answer.as_object().into_iter().flatten() {
                    reply[key] = value.clone();
                }
                self.child.send(&reply)?;
            }
            _ => {}
        }
        Ok(Incoming::Handled)
    }
}

fn signed_out(provider: ProviderId) -> anyhow::Error {
    anyhow::anyhow!(
        "{} is not signed in. Run `kd login {provider}`",
        provider.label()
    )
}

/// `(value, name)` of every choice, looking inside groups.
fn choices(option: &Value) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for entry in option["options"].as_array().into_iter().flatten() {
        if entry["options"].is_array() {
            found.extend(choices(entry));
        } else if let Some(value) = entry["value"].as_str() {
            found.push((
                value.to_string(),
                entry["name"].as_str().unwrap_or(value).to_string(),
            ));
        }
    }
    found
}

/// Finds a choice by value, then by name, then by a unique-enough part of either. `neon` finds
/// `gemini-4-neon`. The shortest match wins, so a base model beats its `-high` variants.
fn pick(option: &Value, wanted: &str) -> Option<(String, String)> {
    let all = choices(option);
    let wanted = wanted.to_lowercase();
    let same = |text: &str| text.to_lowercase() == wanted;
    let part = |text: &str| text.to_lowercase().contains(&wanted);
    all.iter()
        .find(|(value, name)| same(value) || same(name))
        .or_else(|| {
            all.iter()
                .filter(|(value, name)| part(value) || part(name))
                .min_by_key(|(value, _)| value.len())
        })
        .cloned()
}

fn kind_of(tool: &Value, meta: &Value) -> ToolKind {
    let capability = meta["kiro"]["consent"]["capability"]
        .as_str()
        .or(meta["kiro"]["toolId"].as_str());
    match (tool["kind"].as_str(), capability) {
        _ if meta["kiro"]["type"] == "turn_approval" => ToolKind::Edit,
        (Some("read" | "search"), _) | (None, Some("fs_read")) => ToolKind::Read,
        (Some("edit" | "delete" | "move"), _) | (None, Some("fs_write")) => ToolKind::Edit,
        (Some("execute"), _) => ToolKind::Execute,
        _ => ToolKind::Other,
    }
}

/// Every path a permission question names. Policy only trusts a question that names them.
fn paths_of(tool: &Value, meta: &Value) -> Vec<PathBuf> {
    let text = |value: &Value| {
        value
            .as_str()
            .map(|path| PathBuf::from(path.strip_prefix("file://").unwrap_or(path)))
    };
    let list = |value: &Value, key: &str| -> Vec<PathBuf> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| text(entry).or_else(|| text(&entry[key])))
            .collect()
    };
    let mut paths = list(&tool["locations"], "path");
    paths.extend(
        tool["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["type"] == "diff")
            .filter_map(|c| text(&c["path"])),
    );
    paths.extend(list(&meta["kiro"]["files"], "path"));
    paths.extend(text(&meta["kiro"]["consent"]["resource"]));
    for key in ["file_path", "path", "TargetFile", "AbsolutePath"] {
        paths.extend(text(&tool["rawInput"][key]));
    }
    paths.sort();
    paths.dedup();
    paths
}

fn detail_of(tool: &Value, paths: &[PathBuf]) -> String {
    let input = &tool["rawInput"];
    for key in ["command", "CommandLine"] {
        if let Some(command) = input[key].as_str() {
            return command.to_string();
        }
    }
    if paths.is_empty() {
        return describe(input);
    }
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Sink<'_> {
    fn update(&mut self, update: &Value) {
        if self.replaying {
            return;
        }
        let text = || {
            update["content"]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        let id = || {
            update["toolCallId"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                self.text.push_str(&text());
                self.host.emit(AgentEvent::Text { text: text() });
            }
            Some("agent_thought_chunk") => self.host.emit(AgentEvent::Thought { text: text() }),
            Some("tool_call") => {
                let meta = &update["_meta"];
                let paths = paths_of(update, meta);
                let detail = detail_of(update, &paths);
                self.tools
                    .insert(id(), (kind_of(update, meta), paths, detail.clone()));
                self.host.emit(AgentEvent::ToolStart {
                    id: id(),
                    name: update["title"].as_str().unwrap_or("tool").to_string(),
                    detail,
                });
                self.finish_tool(update, id());
            }
            Some("tool_call_update") => self.finish_tool(update, id()),
            _ => {}
        }
    }

    fn finish_tool(&mut self, update: &Value, id: String) {
        if let Some(status @ ("completed" | "failed")) = update["status"].as_str()
            && self.tools.remove(&id).is_some()
        {
            self.host.emit(AgentEvent::ToolEnd {
                id,
                ok: status == "completed",
            });
        }
    }

    /// Answers a permission question and returns the ACP outcome.
    fn permission(&self, params: &Value) -> Value {
        let (tool, meta) = (&params["toolCall"], &params["_meta"]);
        let mut kind = kind_of(tool, meta);
        let mut paths = paths_of(tool, meta);
        let mut detail = detail_of(tool, &paths);
        // The question may only name the call it belongs to.
        if let Some((known, known_paths, known_detail)) = tool["toolCallId"]
            .as_str()
            .and_then(|id| self.tools.get(id))
        {
            if kind == ToolKind::Other {
                kind = *known;
            }
            if paths.is_empty() {
                paths.clone_from(known_paths);
            }
            if detail.is_empty() {
                detail.clone_from(known_detail);
            }
        }
        let choice = |wanted: &str| {
            params["options"]
                .as_array()?
                .iter()
                .find(|option| option["kind"] == wanted)?["optionId"]
                .as_str()
        };
        let once = choice("allow_once");
        let decided = policy::decide(self.mode, kind, &paths, &self.project);
        let decision = match decided {
            // A permanent grant outlives kd, so only the user may hand one out.
            Some(Decision::Deny) => Decision::Deny,
            Some(decision) if once.is_some() => decision,
            _ => {
                if once.is_none() {
                    detail.push_str("\n(this provider only offers a permanent \"always allow\")");
                }
                let title = tool["title"].as_str().unwrap_or("tool").to_string();
                self.host.ask(PermissionRequest {
                    title,
                    detail,
                    kind,
                })
            }
        };
        let chosen = match decision {
            Decision::Deny => choice("reject_once"),
            Decision::Once | Decision::Session => once.or_else(|| choice("allow_always")),
        };
        match chosen {
            Some(option) if !self.host.cancelled() => {
                json!({"outcome": "selected", "optionId": option})
            }
            _ => json!({"outcome": "cancelled"}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Recorder, launch};
    use super::*;
    use std::{collections::BTreeMap, fs, path::Path};

    const MODELS: &str = r#"{"id":"model","type":"select","currentValue":"gemini-4-argon","options":[{"group":"g","options":[{"value":"gemini-4-neon-high","name":"Neon High"},{"value":"gemini-4-neon","name":"Neon"},{"value":"gemini-4-argon","name":"Argon"}]}]}"#;

    /// A scripted agent. Each `say` prints a line, each `hear` logs the next request.
    fn agent(steps: &str) -> String {
        format!(
            r#"echo "$@" > args.txt; : > log.txt
hear() {{ read -r line || exit 0; printf '%s\n' "$line" >> log.txt; }}
ok() {{ hear; printf '{{"jsonrpc":"2.0","id":%s,"result":%s}}\n' "$1" "$2"; }}
say() {{ printf '%s\n' "$1"; }}
{steps}"#
        )
    }

    /// Everything up to a ready Kiro session with autopilot off.
    fn kiro(steps: &str) -> String {
        agent(&format!(
            "ok 1 '{{\"protocolVersion\":1}}'\nok 2 '{{\"sessionId\":\"k-1\"}}'\nok 3 '{{}}'\n{steps}"
        ))
    }

    fn update(body: &str) -> String {
        format!(
            r#"say '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"k-1","update":{body}}}}}'"#
        )
    }

    fn log(dir: &Path) -> Vec<Value> {
        fs::read_to_string(dir.join("project/log.txt"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn run(
        dir: &Path,
        provider: ProviderId,
        body: &str,
        mode: Mode,
        host: &Recorder,
    ) -> Result<Reply> {
        Acp::new(launch(provider, dir, body)).turn("hi", mode, host)
    }

    #[test]
    fn kiro_runs_supervised_and_streams() {
        let dir = tempfile::tempdir().unwrap();
        let body = kiro(&[
            "hear".to_string(),
            "say 'noise'".into(),
            update(r#"{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"hmm"}}"#),
            update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Be"}}"#),
            update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"res"}}"#),
            update(r#"{"sessionUpdate":"tool_call","toolCallId":"t","title":"Sleep","kind":"execute","status":"pending","rawInput":{"command":"sleep 5"}}"#),
            update(r#"{"sessionUpdate":"tool_call_update","toolCallId":"t","status":"in_progress"}"#),
            update(r#"{"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}"#),
            r#"say '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn","usage":{"inputTokens":10,"outputTokens":4,"cacheReadTokens":3}}}'"#.into(),
            "ok 5 '{}'".into(),
            r#"ok 6 '{"stopReason":"max_tokens"}'"#.into(),
        ].join("\n"));
        let mut launch = launch(ProviderId::Kiro, dir.path(), &body);
        launch.instructions = "be kind".into();
        let mut agent = Acp::new(launch);
        let host = Recorder::new(Decision::Deny);
        let reply = agent.turn("hi", Mode::Ask, &host).unwrap();
        assert_eq!(
            (reply.text.as_str(), host.text().as_str()),
            ("Beres", "Beres")
        );
        for event in [
            AgentEvent::Session {
                native_id: "k-1".into(),
            },
            AgentEvent::Thought { text: "hmm".into() },
            AgentEvent::ToolStart {
                id: "t".into(),
                name: "Sleep".into(),
                detail: "sleep 5".into(),
            },
            AgentEvent::ToolEnd {
                id: "t".into(),
                ok: true,
            },
            AgentEvent::Usage {
                usage: Usage {
                    input_tokens: 7,
                    output_tokens: 4,
                    cached_tokens: 3,
                    cost_usd: None,
                },
            },
        ] {
            assert!(host.has(&event), "{event:?}");
        }
        // The process stays up, and the instructions are only sent once.
        agent.turn("again", Mode::Yolo, &host).unwrap();
        assert!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, AgentEvent::Notice { text } if text.contains("limit")))
        );
        let log = log(dir.path());
        assert_eq!(
            fs::read_to_string(dir.path().join("project/args.txt"))
                .unwrap()
                .trim(),
            "acp --agent-engine=v3 --auth-method=cli --workspace-trust=untrusted"
        );
        assert_eq!(
            log[2]["params"],
            json!({"sessionId": "k-1", "configId": "autopilot", "value": "off"})
        );
        assert!(
            log[3]["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .contains("be kind")
        );
        assert_eq!(log[4]["params"]["value"], "on");
        assert_eq!(log[5]["params"]["prompt"][0]["text"], "again");
    }

    #[test]
    fn kiro_is_not_run_when_supervision_fails() {
        let dir = tempfile::tempdir().unwrap();
        let body = agent(
            "ok 1 '{}'\nok 2 '{\"sessionId\":\"k\"}'\nhear; say '{\"id\":3,\"error\":{\"code\":-32602,\"message\":\"nope\"}}'",
        );
        let error = run(
            dir.path(),
            ProviderId::Kiro,
            &body,
            Mode::Ask,
            &Recorder::new(Decision::Deny),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("will not run"), "{error:#}");
    }

    #[test]
    fn antigravity_authenticates_and_finds_neon() {
        let dir = tempfile::tempdir().unwrap();
        let effort = r#"{"id":"thinking","category":"thought_level","options":[{"value":"low"},{"value":"high"}]}"#;
        let mode = r#"{"id":"mode","currentValue":"auto","options":[{"value":"auto"},{"value":"default"}]}"#;
        let chosen = MODELS.replace(
            r#""currentValue":"gemini-4-argon""#,
            r#""currentValue":"gemini-4-neon""#,
        );
        let body = agent(&format!(
            r#"ok 1 '{{"authMethods":[{{"id":"oauth-personal"}}]}}'
ok 2 '{{}}'
ok 3 '{{"sessionId":"a-1","configOptions":[{MODELS},{effort},{mode}]}}'
ok 4 '{{"configOptions":[{chosen},{effort},{mode}]}}'
ok 5 '{{}}'
ok 6 '{{}}'
ok 7 '{{"stopReason":"end_turn"}}'"#
        ));
        let mut launch = launch(ProviderId::Antigravity, dir.path(), &body);
        launch.model = Some("neon".into());
        launch.effort = Some("high".into());
        launch.socket = Some("/run/kd.sock".into());
        launch.mcp = vec![
            McpServer {
                name: "s".into(),
                transport: Transport::Stdio {
                    command: "c".into(),
                    args: vec![],
                    env: BTreeMap::from([("K".into(), "V".into())]),
                },
                source: "claude".into(),
                trusted: true,
                sse: false,
            },
            McpServer {
                name: "h".into(),
                transport: Transport::Http {
                    url: "https://h.test".into(),
                    headers: BTreeMap::new(),
                },
                source: "claude".into(),
                trusted: true,
                sse: false,
            },
        ];
        let host = Recorder::new(Decision::Deny);
        Acp::new(launch).turn("hi", Mode::Ask, &host).unwrap();
        assert!(host.has(&AgentEvent::Model {
            name: "Neon".into()
        }));
        let log = log(dir.path());
        assert_eq!(log[1]["params"]["methodId"], "oauth-personal");
        let servers = &log[2]["params"]["mcpServers"];
        assert_eq!(
            (
                &servers[0]["name"],
                &servers[1]["env"][0]["value"],
                &servers[2]["type"]
            ),
            (&json!("kd"), &json!("V"), &json!("http"))
        );
        assert_eq!(log[3]["params"]["value"], "gemini-4-neon");
        assert_eq!(
            (&log[4]["params"]["configId"], &log[4]["params"]["value"]),
            (&json!("thinking"), &json!("high"))
        );
        assert_eq!(
            (&log[5]["params"]["configId"], &log[5]["params"]["value"]),
            (&json!("mode"), &json!("default"))
        );
    }

    #[test]
    fn unknown_models_list_the_real_ones() {
        let dir = tempfile::tempdir().unwrap();
        for (options, wanted, expected) in [
            (format!("[{MODELS}]"), "llama", "gemini-4-argon"),
            ("[]".into(), "neon", "model choice"),
        ] {
            let body = agent(&format!(
                "ok 1 '{{\"authMethods\":[]}}'\nok 2 '{{\"sessionId\":\"a\",\"configOptions\":{options}}}'"
            ));
            let mut launch = launch(ProviderId::Antigravity, dir.path(), &body);
            launch.model = Some(wanted.into());
            let error = Acp::new(launch)
                .turn("hi", Mode::Ask, &Recorder::new(Decision::Deny))
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn missing_effort_is_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let mut launch = launch(
            ProviderId::Kiro,
            dir.path(),
            &kiro("ok 4 '{\"stopReason\":\"end_turn\"}'"),
        );
        launch.effort = Some("max".into());
        let host = Recorder::new(Decision::Deny);
        Acp::new(launch).turn("hi", Mode::Ask, &host).unwrap();
        assert!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, AgentEvent::Notice { text } if text.contains("max")))
        );
    }

    #[test]
    fn signed_out_points_at_kd_login() {
        let dir = tempfile::tempdir().unwrap();
        let host = Recorder::new(Decision::Deny);
        for body in [
            "ok 1 '{}'\nhear; say 'Open the following link to authenticate the ACP server: https://accounts.google.com/x'; sleep 9",
            "ok 1 '{}'\nhear; say '{\"id\":2,\"error\":{\"code\":-32000,\"message\":\"auth\"}}'",
            "ok 1 '{}'\nhear; say '{\"id\":2,\"error\":{\"code\":-32603,\"message\":\"No browser is available here\"}}'",
        ] {
            let error = Acp::new(launch(ProviderId::Antigravity, dir.path(), &agent(body)))
                .verify(&host)
                .unwrap_err();
            assert!(
                error.to_string().contains("kd login antigravity"),
                "{error}"
            );
        }
        let error = run(
            dir.path(),
            ProviderId::Kiro,
            "echo nope >&2; exit 1",
            Mode::Ask,
            &host,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("Kiro stopped") || error.to_string().contains("listening"),
            "{error}"
        );
    }

    #[test]
    fn resuming_hides_history_and_survives_a_lost_session() {
        let dir = tempfile::tempdir().unwrap();
        let old = update(r#"{"sessionUpdate":"agent_message_chunk","content":{"text":"old"}}"#);
        let found = agent(&format!(
            "ok 1 '{{}}'\nhear; {old}; say '{{\"id\":2,\"result\":{{}}}}'\nok 3 '{{}}'\nok 4 '{{\"stopReason\":\"end_turn\"}}'"
        ));
        let lost = agent(
            "ok 1 '{}'\nhear; say '{\"id\":2,\"error\":{\"code\":1,\"message\":\"gone\"}}'\nok 3 '{\"sessionId\":\"k-9\"}'\nok 4 '{}'\nok 5 '{\"stopReason\":\"end_turn\"}'",
        );
        for (body, id, notices) in [(found, "k-0", 0), (lost, "k-9", 1)] {
            let mut launch = launch(ProviderId::Kiro, dir.path(), &body);
            launch.resume = Some("k-0".into());
            let host = Recorder::new(Decision::Deny);
            assert_eq!(
                Acp::new(launch).turn("hi", Mode::Ask, &host).unwrap().text,
                ""
            );
            assert!(host.has(&AgentEvent::Session {
                native_id: id.into()
            }));
            let count = host
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, AgentEvent::Notice { .. }))
                .count();
            assert_eq!(count, notices);
        }
    }

    fn question(tool: &str, options: &str, meta: &str) -> String {
        format!(
            r#"say '{{"jsonrpc":"2.0","id":"p","method":"session/request_permission","params":{{"toolCall":{tool},"options":{options},"_meta":{meta}}}}}'; hear"#
        )
    }

    const ALL: &str = r#"[{"optionId":"yes","kind":"allow_once"},{"optionId":"ever","kind":"allow_always"},{"optionId":"no","kind":"reject_once"}]"#;
    const EVER: &str = r#"[{"optionId":"ever","kind":"allow_always"}]"#;

    #[test]
    fn permissions_follow_the_mode_and_the_user() {
        let inside =
            r#"{"toolCallId":"x","title":"Write","kind":"edit","locations":[{"path":"a.rs"}]}"#;
        let outside = r#"{"toolCallId":"x","title":"Write","kind":"edit","content":[{"type":"diff","path":"/etc/passwd"}]}"#;
        let bare = r#"{"toolCallId":"x","title":"Write File"}"#;
        let consent = r#"{"kiro":{"consent":{"capability":"fs_write","resource":"probe.txt"}}}"#;
        let review = r#"{"kiro":{"type":"turn_approval","files":[{"path":"a.rs"},"b.rs"]}}"#;
        // mode, tool, options, meta, the user's answer, questions that reached the user, chosen option
        let cases = [
            (
                Mode::Ask,
                inside,
                ALL,
                "{}",
                Decision::Once,
                1,
                json!("yes"),
            ),
            (Mode::Ask, inside, ALL, "{}", Decision::Deny, 1, json!("no")),
            (
                Mode::Edits,
                inside,
                ALL,
                "{}",
                Decision::Deny,
                0,
                json!("yes"),
            ),
            (
                Mode::Edits,
                outside,
                ALL,
                "{}",
                Decision::Deny,
                1,
                json!("no"),
            ),
            (
                Mode::Edits,
                bare,
                ALL,
                consent,
                Decision::Deny,
                0,
                json!("yes"),
            ),
            (
                Mode::Edits,
                bare,
                ALL,
                review,
                Decision::Deny,
                0,
                json!("yes"),
            ),
            (
                Mode::Plan,
                inside,
                ALL,
                "{}",
                Decision::Once,
                0,
                json!("no"),
            ),
            // YOLO still never grants something permanent on its own.
            (
                Mode::Yolo,
                inside,
                EVER,
                "{}",
                Decision::Deny,
                1,
                Value::Null,
            ),
            (
                Mode::Yolo,
                inside,
                EVER,
                "{}",
                Decision::Session,
                1,
                json!("ever"),
            ),
        ];
        for (mode, tool, options, meta, user, asked, chosen) in cases {
            let dir = tempfile::tempdir().unwrap();
            let body = kiro(&format!(
                "hear\n{}\nsay '{{\"id\":4,\"result\":{{\"stopReason\":\"end_turn\"}}}}'",
                question(tool, options, meta)
            ));
            let host = Recorder::new(user);
            run(dir.path(), ProviderId::Kiro, &body, mode, &host).unwrap();
            let outcome = log(dir.path()).pop().unwrap()["result"]["outcome"].clone();
            assert_eq!(outcome["optionId"], chosen, "{mode} {tool} {meta}");
            assert_eq!(
                host.asked.lock().unwrap().len(),
                asked,
                "{mode} {tool} {meta}"
            );
        }
    }

    #[test]
    fn a_bare_question_borrows_from_its_tool_call() {
        let dir = tempfile::tempdir().unwrap();
        let start = update(
            r#"{"sessionUpdate":"tool_call","toolCallId":"x","title":"Run","kind":"execute","rawInput":{"command":"rm -rf build"}}"#,
        );
        let body = kiro(&format!(
            "hear\n{start}\n{}\nsay '{{\"id\":4,\"result\":{{}}}}'",
            question(r#"{"toolCallId":"x","title":"Run"}"#, ALL, "{}")
        ));
        let host = Recorder::new(Decision::Once);
        run(dir.path(), ProviderId::Kiro, &body, Mode::Edits, &host).unwrap();
        let asked = host.asked.lock().unwrap();
        assert_eq!(
            (asked[0].detail.as_str(), asked[0].kind),
            ("rm -rf build", ToolKind::Execute)
        );
    }

    #[test]
    fn other_requests_are_declined() {
        let dir = tempfile::tempdir().unwrap();
        let body = kiro(
            r#"hear
say '{"id":"e","method":"elicitation/create","params":{}}'; hear
say '{"id":"f","method":"fs/read_text_file","params":{"path":"/etc/passwd"}}'; hear
say '{"method":"_kiro/whatever","params":{}}'
say '{"id":4,"result":{"stopReason":"refusal"}}'"#,
        );
        let error = run(
            dir.path(),
            ProviderId::Kiro,
            &body,
            Mode::Yolo,
            &Recorder::new(Decision::Once),
        )
        .unwrap_err();
        assert!(error.to_string().contains("refused"));
        let log = log(dir.path());
        assert_eq!(log[4]["result"]["action"], "decline");
        assert_eq!(log[5]["error"]["code"], -32601);
    }

    #[test]
    fn cancelling_keeps_a_cooperative_agent() {
        let dir = tempfile::tempdir().unwrap();
        let chunk = update(r#"{"sessionUpdate":"agent_message_chunk","content":{"text":"stop"}}"#);
        let body = kiro(&format!(
            "hear\n{chunk}\nhear; say '{{\"id\":4,\"result\":{{\"stopReason\":\"cancelled\"}}}}'; hear"
        ));
        let mut host = Recorder::new(Decision::Deny);
        host.cancel_on = Some("stop");
        let mut agent = Acp::new(launch(ProviderId::Kiro, dir.path(), &body));
        let reply = agent.turn("hi", Mode::Ask, &host).unwrap();
        assert!(reply.cancelled && agent.live.is_some());
        assert_eq!(log(dir.path()).last().unwrap()["method"], "session/cancel");
        // Cancelled before the session even opened.
        let error = Acp::new(launch(ProviderId::Kiro, dir.path(), "sleep 30"))
            .turn("hi", Mode::Ask, &host)
            .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }
}
