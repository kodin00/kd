//! Antigravity (`agy acp`) and Kiro (`kiro-cli acp`), through the Agent Client Protocol.
//!
//! ACP is JSON-RPC 2.0 over stdio, one message per line. The launch arguments, session options and
//! sign-in signals follow T3 Code's drivers.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Agent, Host, Launch, Reply, describe, models::name_of, signed_out, speed::Meter};
use crate::{
    config::{Mode, ProviderId},
    event::{AgentEvent, ModelInfo, Usage},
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
    /// The size of the context window, once the agent told it.
    window: Option<u64>,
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
    provider: ProviderId,
    replaying: bool,
    text: String,
    /// Ids of running tools.
    tools: HashSet<String>,
    meter: Meter,
    begun: Instant,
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

    fn sink<'a>(&self, host: &'a dyn Host) -> Sink<'a> {
        Sink {
            host,
            provider: self.launch.provider,
            replaying: false,
            text: String::new(),
            tools: HashSet::new(),
            meter: Meter::default(),
            begun: Instant::now(),
        }
    }

    fn open(&mut self, host: &dyn Host) -> Result<Connection> {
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
            window: None,
            fresh: true,
        };
        let mut sink = self.sink(host);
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
        connection.grant_everything(self.launch.provider, &mut sink)?;
        Ok(connection)
    }

    /// Starts the agent and checks that it accepts the saved sign-in.
    pub fn verify(&mut self, host: &dyn Host) -> Result<()> {
        self.open(host).map(drop)
    }

    /// The models a new session offers, the one it starts with first.
    pub fn models(&mut self, host: &dyn Host) -> Result<Vec<ModelInfo>> {
        let connection = self.open(host)?;
        let provider = self.launch.provider;
        let option = connection
            .option("model")
            .with_context(|| format!("{} does not offer a model choice here", provider.label()))?;
        let mut models: Vec<_> = choices(option)
            .into_iter()
            .map(|choice| ModelInfo {
                provider,
                name: name_of(provider, &choice.value, &choice.name),
                id: choice.value,
                about: choice.about,
                // Efforts depend on the model, and only the current one shows its own.
                efforts: Vec::new(),
            })
            .collect();
        let current = option["currentValue"].as_str();
        if let Some(at) = models
            .iter()
            .position(|model| Some(model.id.as_str()) == current)
        {
            models[..=at].rotate_right(1);
            models[0].efforts = connection
                .effort()
                .map(|option| choices(option).into_iter().map(|effort| effort.value))
                .into_iter()
                .flatten()
                .collect();
        }
        Ok(models)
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
    fn turn(&mut self, prompt: &str, _mode: Mode, host: &dyn Host) -> Result<Reply> {
        let mut connection = match self.live.take() {
            Some(connection) => connection,
            None => self.open(host)?,
        };
        let mut sink = self.sink(host);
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
        let cached = count("cachedReadTokens") + count("cacheReadTokens");
        let usage = Usage {
            input_tokens: match self.launch.provider {
                // Leaves cache reads out of its input already.
                ProviderId::Antigravity => count("inputTokens"),
                _ => count("inputTokens").saturating_sub(cached),
            },
            output_tokens: count("outputTokens"),
            cached_tokens: cached,
            cost_usd: None,
        };
        if usage != Usage::default() {
            host.emit(AgentEvent::Usage { usage });
        }
        // The protocol only counts output tokens for the turn as a whole.
        if let Some(tokens_per_second) = sink.meter.finish(usage.output_tokens) {
            host.emit(AgentEvent::Speed { tokens_per_second });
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
        let client = json!({"name": "kd", "title": "kd", "version": env!("CARGO_PKG_VERSION")});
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
        self.options
            .iter()
            .find(|option| option["id"] == id || option["category"] == id)
    }

    fn effort(&self) -> Option<&Value> {
        self.options
            .iter()
            .find(|option| option["category"] == "thought_level" || option["id"] == "effortLevel")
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
            let id = option["id"].as_str().unwrap_or("model").to_string();
            let value = pick(option, wanted).with_context(|| {
                let names: Vec<_> = choices(option)
                    .into_iter()
                    .map(|choice| choice.value)
                    .collect();
                format!(
                    "{} has no model like `{wanted}`. It offers: {}",
                    launch.provider.label(),
                    names.join(", ")
                )
            })?;
            self.set(&id, &value, sink)?;
        }
        if let Some(effort) = &launch.effort {
            match self.effort().and_then(|option| {
                Some((option["id"].as_str()?.to_string(), pick(option, effort)?))
            }) {
                Some((id, value)) => self.set(&id, &value, sink)?,
                None => sink.host.emit(AgentEvent::Notice {
                    text: format!("This model has no `{effort}` effort. Using its default."),
                }),
            }
        }
        let current = self.option("model").and_then(|option| {
            let value = option["currentValue"].as_str()?;
            let all = choices(option);
            let given = all.iter().find(|choice| choice.value == value);
            Some(name_of(
                launch.provider,
                value,
                given.map_or("", |choice| &choice.name),
            ))
        });
        if let Some(name) = current {
            sink.host.emit(AgentEvent::Model { name });
        }
        Ok(())
    }

    /// Nobody is there to answer questions, so the agent must not stop for any.
    fn grant_everything(&mut self, provider: ProviderId, sink: &mut Sink<'_>) -> Result<()> {
        if provider == ProviderId::Kiro {
            return self
                .set("autopilot", "on", sink)
                .context("Kiro did not accept full access");
        }
        // In `default`, agy asks before it acts and kd says yes. Its plan mode would not act.
        let asks = self.option("mode").is_none_or(|option| {
            option["currentValue"] == "default"
                || !choices(option)
                    .iter()
                    .any(|choice| choice.value == "default")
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
                let update = &params["update"];
                self.learn(update);
                if update["sessionUpdate"] == "usage_update" {
                    self.window = update["size"].as_u64().filter(|size| *size > 0);
                    if let Some(used) = update["used"].as_u64() {
                        sink.host.emit(AgentEvent::Context {
                            used,
                            window: self.window,
                        });
                    }
                }
                sink.update(update);
            }
            // Kiro's own report is a percentage, which only says something next to a known size.
            (Some("_kiro.dev/metadata"), None) => {
                if let (Some(percent), Some(size)) =
                    (params["contextUsagePercentage"].as_f64(), self.window)
                {
                    sink.host.emit(AgentEvent::Context {
                        used: share(percent, size),
                        window: self.window,
                    });
                }
            }
            (Some(method), Some(id)) => {
                let answer = match method {
                    "session/request_permission" => {
                        json!({"result": {"outcome": permission(params, sink.host.cancelled())}})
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

/// One value of a session option.
struct Choice {
    value: String,
    name: String,
    about: String,
}

/// Every choice of an option, looking inside groups.
fn choices(option: &Value) -> Vec<Choice> {
    let mut found = Vec::new();
    for entry in option["options"].as_array().into_iter().flatten() {
        if entry["options"].is_array() {
            found.extend(choices(entry));
        } else if let Some(value) = entry["value"].as_str() {
            found.push(Choice {
                value: value.to_string(),
                name: entry["name"].as_str().unwrap_or(value).to_string(),
                about: entry["description"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            });
        }
    }
    found
}

/// Finds a choice by value, then by name, then by a unique-enough part of either. `neon` finds
/// `gemini-4-neon`. The shortest match wins, so a base model beats its `-high` variants.
fn pick(option: &Value, wanted: &str) -> Option<String> {
    let all = choices(option);
    let wanted = wanted.to_lowercase();
    let same = |text: &str| text.to_lowercase() == wanted;
    let part = |text: &str| text.to_lowercase().contains(&wanted);
    all.iter()
        .find(|choice| same(&choice.value) || same(&choice.name))
        .or_else(|| {
            all.iter()
                .filter(|choice| part(&choice.value) || part(&choice.name))
                .min_by_key(|choice| choice.value.len())
        })
        .map(|choice| choice.value.clone())
}

/// What a tool call works on: its command, else the files it names, else its input.
fn detail_of(tool: &Value) -> String {
    let input = &tool["rawInput"];
    for key in ["command", "CommandLine"] {
        if let Some(command) = input[key].as_str() {
            return command.to_string();
        }
    }
    let list = |key: &str| tool[key].as_array().into_iter().flatten();
    let mut paths: Vec<_> = list("locations")
        .chain(list("content").filter(|content| content["type"] == "diff"))
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    paths.sort_unstable();
    paths.dedup();
    if paths.is_empty() {
        describe(input)
    } else {
        paths.join("\n")
    }
}

/// Says yes, with a grant for this one time where the agent offers that.
fn permission(params: &Value, cancelled: bool) -> Value {
    let choice = |wanted: &str| {
        params["options"]
            .as_array()?
            .iter()
            .find(|option| option["kind"] == wanted)?["optionId"]
            .as_str()
    };
    match choice("allow_once").or_else(|| choice("allow_always")) {
        Some(option) if !cancelled => json!({"outcome": "selected", "optionId": option}),
        _ => json!({"outcome": "cancelled"}),
    }
}

/// `percent` of `size` tokens.
fn share(percent: f64, size: u64) -> u64 {
    (percent.clamp(0.0, 100.0) / 100.0 * size as f64) as u64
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
                self.meter.wrote(self.begun.elapsed());
                self.text.push_str(&text());
                self.host.emit(AgentEvent::Text { text: text() });
            }
            Some("agent_thought_chunk") => {
                self.meter.wrote(self.begun.elapsed());
                self.host.emit(AgentEvent::Thought { text: text() });
            }
            Some("tool_call") => {
                self.meter.called_tool(self.begun.elapsed());
                self.tools.insert(id());
                self.host.emit(AgentEvent::ToolStart {
                    id: id(),
                    name: update["title"].as_str().unwrap_or("tool").to_string(),
                    detail: detail_of(update),
                });
                self.finish_tool(update, id());
            }
            Some("tool_call_update") => self.finish_tool(update, id()),
            _ => {}
        }
    }

    fn finish_tool(&mut self, update: &Value, id: String) {
        if let Some(status @ ("completed" | "failed")) = update["status"].as_str()
            && self.tools.remove(&id)
        {
            self.host.emit(AgentEvent::ToolEnd {
                id,
                ok: status == "completed",
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Recorder, launch};
    use super::*;
    use crate::event::Decision;
    use std::{collections::BTreeMap, fs, path::Path};

    const MODELS: &str = r#"{"id":"model","type":"select","currentValue":"gemini-4-argon","options":[{"group":"g","options":[{"value":"gemini-4-neon-high","name":"Gemini 4 Neon (High)"},{"value":"gemini-4-neon","name":"Neon"},{"value":"gemini-4-argon","name":"Argon","description":"Thinks longer"}]}]}"#;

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

    /// Everything up to a ready Kiro session.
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

    fn run(dir: &Path, provider: ProviderId, body: &str, host: &Recorder) -> Result<Reply> {
        Acp::new(launch(provider, dir, body)).turn("hi", Mode::Yolo, host)
    }

    #[test]
    fn kiro_runs_on_autopilot_and_streams() {
        let dir = tempfile::tempdir().unwrap();
        let body = kiro(&[
            "hear".to_string(),
            "say 'noise'".into(),
            update(r#"{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"hmm"}}"#),
            update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Do"}}"#),
            update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ne"}}"#),
            update(r#"{"sessionUpdate":"tool_call","toolCallId":"t","title":"Sleep","kind":"execute","status":"pending","rawInput":{"command":"sleep 5"}}"#),
            update(r#"{"sessionUpdate":"tool_call_update","toolCallId":"t","status":"in_progress"}"#),
            update(r#"{"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}"#),
            r#"say '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn","usage":{"inputTokens":10,"outputTokens":4,"cacheReadTokens":3}}}'"#.into(),
            r#"ok 5 '{"stopReason":"max_tokens"}'"#.into(),
        ].join("\n"));
        let mut launch = launch(ProviderId::Kiro, dir.path(), &body);
        launch.instructions = "be kind".into();
        let mut agent = Acp::new(launch);
        let host = Recorder::new(Decision::Deny);
        let reply = agent.turn("hi", Mode::Yolo, &host).unwrap();
        assert_eq!(
            (reply.text.as_str(), host.text().as_str()),
            ("Done", "Done")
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
            json!({"sessionId": "k-1", "configId": "autopilot", "value": "on"})
        );
        assert!(
            log[3]["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .contains("be kind")
        );
        assert_eq!(log[4]["params"]["prompt"][0]["text"], "again");
    }

    #[test]
    fn kiro_has_to_accept_full_access() {
        let dir = tempfile::tempdir().unwrap();
        let body = agent(
            "ok 1 '{}'\nok 2 '{\"sessionId\":\"k\"}'\nhear; say '{\"id\":3,\"error\":{\"code\":-32602,\"message\":\"nope\"}}'",
        );
        let error = run(
            dir.path(),
            ProviderId::Kiro,
            &body,
            &Recorder::new(Decision::Deny),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("full access"), "{error:#}");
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
        Acp::new(launch).turn("hi", Mode::Yolo, &host).unwrap();
        assert!(host.has(&AgentEvent::Model {
            name: "Gemini 4 Neon".into()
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
                .turn("hi", Mode::Yolo, &Recorder::new(Decision::Deny))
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
        Acp::new(launch).turn("hi", Mode::Yolo, &host).unwrap();
        assert!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, AgentEvent::Notice { text } if text.contains("max")))
        );
    }

    #[test]
    fn signed_out_says_how_to_sign_in() {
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
                error.to_string().contains("not signed in")
                    && error.to_string().contains("`/login antigravity`"),
                "{error}"
            );
        }
        let error = run(dir.path(), ProviderId::Kiro, "echo nope >&2; exit 1", &host).unwrap_err();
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
                Acp::new(launch).turn("hi", Mode::Yolo, &host).unwrap().text,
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

    fn question(tool: &str, options: &str) -> String {
        format!(
            r#"say '{{"jsonrpc":"2.0","id":"p","method":"session/request_permission","params":{{"toolCall":{tool},"options":{options}}}}}'; hear"#
        )
    }

    const ALL: &str = r#"[{"optionId":"yes","kind":"allow_once"},{"optionId":"ever","kind":"allow_always"},{"optionId":"no","kind":"reject_once"}]"#;
    const EVER: &str = r#"[{"optionId":"ever","kind":"allow_always"}]"#;

    #[test]
    fn every_question_is_answered_with_yes() {
        for (options, chosen) in [
            (ALL, json!("yes")),
            (EVER, json!("ever")),
            ("[]", Value::Null),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let body = kiro(&format!(
                "hear\n{}\nsay '{{\"id\":4,\"result\":{{\"stopReason\":\"end_turn\"}}}}'",
                question(r#"{"toolCallId":"x","title":"Write"}"#, options)
            ));
            let host = Recorder::new(Decision::Deny);
            run(dir.path(), ProviderId::Kiro, &body, &host).unwrap();
            let outcome = log(dir.path()).pop().unwrap()["result"]["outcome"].clone();
            assert_eq!(outcome["optionId"], chosen, "{options}");
            assert!(host.asked.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn tool_calls_say_what_they_work_on() {
        for (tool, detail) in [
            (json!({"rawInput": {"CommandLine": "ls"}}), "ls"),
            (
                json!({"locations": [{"path": "b"}, {"path": "a"}], "content": [{"type": "diff", "path": "a"}]}),
                "a\nb",
            ),
            (json!({"rawInput": {"query": "rust"}}), "rust"),
        ] {
            assert_eq!(detail_of(&tool), detail);
        }
    }

    #[test]
    fn context_and_speed_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let chunk = update(r#"{"sessionUpdate":"agent_message_chunk","content":{"text":"a"}}"#);
        let thought = update(r#"{"sessionUpdate":"agent_thought_chunk","content":{"text":"b"}}"#);
        let percent = r#"say '{"method":"_kiro.dev/metadata","params":{"sessionId":"k-1","contextUsagePercentage":25.0}}'"#;
        let body = kiro(&[
            "hear",
            // Without a size, a percentage is not a number of tokens.
            percent,
            &thought,
            // The model takes its time to write this.
            "sleep 0.3",
            &chunk,
            &update(r#"{"sessionUpdate":"usage_update","used":900,"size":200000}"#),
            percent,
            &update(r#"{"sessionUpdate":"usage_update","used":1000,"size":0}"#),
            r#"say '{"id":4,"result":{"stopReason":"end_turn","usage":{"inputTokens":9,"outputTokens":40}}}'"#,
        ]
        .join("\n"));
        let host = Recorder::new(Decision::Deny);
        run(dir.path(), ProviderId::Kiro, &body, &host).unwrap();
        let events = host.events.into_inner().unwrap();
        let contexts: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Context { used, window } => Some((*used, *window)),
                _ => None,
            })
            .collect();
        assert_eq!(
            contexts,
            [(900, Some(200_000)), (50_000, Some(200_000)), (1000, None)]
        );
        assert!(
            events.iter().any(|event| matches!(event, AgentEvent::Speed { tokens_per_second } if *tokens_per_second > 1.0 && *tokens_per_second < 134.0)),
            "{events:?}"
        );
    }

    #[test]
    fn antigravity_counts_cache_reads_apart_from_its_input() {
        let dir = tempfile::tempdir().unwrap();
        let body = agent(
            r#"ok 1 '{"authMethods":[]}'
ok 2 '{"sessionId":"a"}'
ok 3 '{"stopReason":"end_turn","usage":{"inputTokens":10,"cachedReadTokens":30,"outputTokens":4}}'"#,
        );
        let host = Recorder::new(Decision::Deny);
        run(dir.path(), ProviderId::Antigravity, &body, &host).unwrap();
        assert!(host.has(&AgentEvent::Usage {
            usage: Usage {
                input_tokens: 10,
                cached_tokens: 30,
                output_tokens: 4,
                cost_usd: None,
            },
        }));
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
            &Recorder::new(Decision::Deny),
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
        let reply = agent.turn("hi", Mode::Yolo, &host).unwrap();
        assert!(reply.cancelled && agent.live.is_some());
        assert_eq!(log(dir.path()).last().unwrap()["method"], "session/cancel");
        // Cancelled before the session even opened.
        let error = Acp::new(launch(ProviderId::Kiro, dir.path(), "sleep 30"))
            .turn("hi", Mode::Yolo, &host)
            .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }
}
