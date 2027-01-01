//! Which models a provider offers, asked of the vendor's own CLI, and what people call them.

use std::{
    collections::HashSet,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{
    Host, Launch, acp,
    auth::{self, Status},
    claude, codex, signed_out,
};
use crate::{
    config::ProviderId,
    event::{AgentEvent, Decision, ModelInfo, PermissionRequest},
    process::{LineChild, Next, Spec},
};

/// How long a provider may take to answer.
const PATIENCE: Duration = Duration::from_secs(20);

/// Lists the models this account may use, the provider's default first. Never opens a browser.
pub fn list(id: ProviderId, spec: &Spec) -> Result<Vec<ModelInfo>> {
    list_within(id, spec, PATIENCE)
}

fn list_within(id: ProviderId, spec: &Spec, patience: Duration) -> Result<Vec<ModelInfo>> {
    let deadline = Deadline(Instant::now() + patience);
    let found = match id {
        ProviderId::Claude => of_claude(spec, &deadline),
        ProviderId::Codex => codex::models(spec, &deadline),
        ProviderId::Kiro => of_kiro(spec, &deadline),
        ProviderId::Antigravity => of_antigravity(spec, &deadline),
    };
    match found {
        Ok(models) if models.is_empty() => bail!("{} offers no models", id.label()),
        Ok(models) => Ok(distinct(models)),
        Err(_) if deadline.cancelled() => {
            bail!("{} took too long to list its models", id.label())
        }
        Err(error) => Err(error),
    }
}

/// A listener that hears nothing, answers nothing and gives up in time.
struct Deadline(Instant);

impl Deadline {
    fn left(&self) -> Duration {
        self.0.saturating_duration_since(Instant::now())
    }

    /// The next line, or `None` when there are no more.
    fn line(&self, child: &LineChild) -> Result<Option<String>> {
        loop {
            match child.next() {
                Next::Line(line) => return Ok(Some(line)),
                Next::Closed => return Ok(None),
                Next::Idle if self.cancelled() => bail!("timed out"),
                Next::Idle => {}
            }
        }
    }
}

impl Host for Deadline {
    fn emit(&self, _event: AgentEvent) {}

    fn ask(&self, _request: PermissionRequest) -> Decision {
        Decision::Deny
    }

    fn cancelled(&self) -> bool {
        self.left().is_zero()
    }
}

/// Keeps the first of every id, and tells different ids with the same name apart.
fn distinct(models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    let (mut ids, mut names) = (HashSet::new(), HashSet::new());
    models
        .into_iter()
        .filter(|model| ids.insert(model.id.clone()))
        .map(|mut model| {
            if !names.insert(model.name.clone()) {
                model.name = format!("{} ({})", model.name, model.id);
            }
            model
        })
        .collect()
}

/// Claude Code names its models when a client introduces itself, before any prompt.
fn of_claude(spec: &Spec, deadline: &Deadline) -> Result<Vec<ModelInfo>> {
    const ID: ProviderId = ProviderId::Claude;
    if auth::status_within(ID, spec, deadline.left()) == Status::SignedOut {
        return Err(signed_out(ID));
    }
    let settings = claude::guard(&spec.cwd, true).to_string();
    let mut child = LineChild::spawn(&spec.clone().args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        // A question about models starts no MCP server and no hook, and leaves no session behind.
        "--strict-mcp-config",
        "--no-session-persistence",
        "--settings",
        &settings,
    ]))?;
    child.send(&json!({"type": "control_request", "request_id": "kd-models", "request": {"subtype": "initialize"}}))?;
    let answer = loop {
        let Some(line) = deadline.line(&child)? else {
            bail!("Claude Code stopped early.\n{}", child.stderr_tail());
        };
        match serde_json::from_str::<Value>(&line) {
            Ok(message) if message["type"] == "control_response" => break message,
            _ => {}
        }
    };
    let listed = answer["response"]["response"]["models"]
        .as_array()
        .context("Claude Code did not list its models")?;
    let (default, named): (Vec<_>, Vec<_>) =
        listed.iter().partition(|model| model["value"] == "default");
    let first = default.first().map(|model| &model["resolvedModel"]);
    // The default repeats one of the others, which describes itself better.
    let (ahead, rest): (Vec<_>, Vec<_>) = named
        .into_iter()
        .partition(|model| Some(&model["resolvedModel"]) == first);
    Ok(ahead
        .into_iter()
        .chain(default)
        .chain(rest)
        .filter_map(|model| {
            let id = model["resolvedModel"]
                .as_str()
                .or(model["value"].as_str())?;
            let text = |key: &str| model[key].as_str().unwrap_or_default();
            Some(ModelInfo {
                provider: ID,
                id: id.to_string(),
                name: name_of(ID, id, text("displayName")),
                about: text("description").to_string(),
                efforts: model["supportedEffortLevels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|effort| Some(effort.as_str()?.to_string()))
                    .collect(),
            })
        })
        .collect())
}

fn of_kiro(spec: &Spec, deadline: &Deadline) -> Result<Vec<ModelInfo>> {
    const ID: ProviderId = ProviderId::Kiro;
    // Signed out, the command below opens a browser. Not even an unclear answer may lead there.
    match auth::status_within(ID, spec, deadline.left()) {
        Status::SignedIn => {}
        Status::SignedOut => return Err(signed_out(ID)),
        Status::Unknown => bail!("Kiro does not say whether it is signed in"),
    }
    let mut child =
        LineChild::spawn(
            &spec
                .clone()
                .args(["chat", "--list-models", "--format", "json"]),
        )?;
    child.close_input();
    let mut output = String::new();
    while let Some(line) = deadline.line(&child)? {
        // Warnings may come before it.
        if !output.is_empty() || line.starts_with('{') {
            output.push_str(&line);
            output.push('\n');
        }
    }
    let listed: Value = serde_json::Deserializer::from_str(&output)
        .into_iter()
        .next()
        .and_then(std::result::Result::ok)
        .with_context(|| format!("Kiro did not list its models.\n{}", child.stderr_tail()))?;
    let mut models: Vec<_> = listed["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = model["model_id"].as_str()?;
            let text = |key: &str| model[key].as_str().unwrap_or_default();
            Some(ModelInfo {
                provider: ID,
                id: id.to_string(),
                name: name_of(ID, id, text("model_name")),
                about: text("description").to_string(),
                // Kiro only tells them inside a session.
                efforts: Vec::new(),
            })
        })
        .collect();
    models.sort_by_key(|model| listed["default_model"] != model.id.as_str());
    Ok(models)
}

/// Antigravity only names its models in a session. It gets one without any servers.
fn of_antigravity(spec: &Spec, deadline: &Deadline) -> Result<Vec<ModelInfo>> {
    acp::Acp::new(Launch {
        provider: ProviderId::Antigravity,
        spec: spec.clone(),
        model: None,
        effort: None,
        instructions: String::new(),
        resume: None,
        spent: 0.0,
        mcp: Vec::new(),
        socket: None,
        trusted: false,
        project: spec.cwd.clone(),
        kd: PathBuf::new(),
        scratch: PathBuf::new(),
        codex_home: PathBuf::new(),
    })
    .models(deadline)
}

/// The full name people know a model by, made from its id alone: `claude-opus-5-6` is
/// `Claude Opus 5.6`. An id of an unknown shape stays as it is.
#[must_use]
pub fn full_name(id: ProviderId, model: &str) -> String {
    // Claude Code marks the variant with a long context window like this.
    let (base, long) = match model.strip_suffix("[1m]") {
        Some(base) => (base, " (1M context)"),
        None => (model, ""),
    };
    let parts: Vec<&str> = base.split('-').collect();
    let name = match (id, parts.as_slice()) {
        (ProviderId::Claude, ["opus" | "sonnet" | "haiku" | "fable"]) => {
            format!("Claude {}", capital(base))
        }
        (ProviderId::Kiro, ["auto"]) => "Kiro Auto".into(),
        (_, ["gpt", rest @ ..]) if !rest.is_empty() => {
            let rest: Vec<_> = rest.iter().map(|part| capital(part)).collect();
            format!("GPT-{}", rest.join("-"))
        }
        (_, ["claude" | "gemini", rest @ ..]) if !rest.is_empty() => words(&parts),
        _ => return model.to_string(),
    };
    format!("{name}{long}")
}

/// The name to show for a listed model. Providers often leave their own name out of it, or repeat
/// the id.
pub(super) fn name_of(id: ProviderId, model: &str, given: &str) -> String {
    let full = full_name(id, model);
    let vendor = full.split([' ', '-']).next().unwrap_or_default();
    let complete = given
        .get(..vendor.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(vendor));
    if given.is_empty() || given == model || (full != model && !complete) {
        full
    } else {
        given.to_string()
    }
}

/// `["claude", "haiku", "4", "5", "20251001"]` as `Claude Haiku 4.5`.
fn words(parts: &[&str]) -> String {
    let number = |part: &str| part.chars().all(|c| c.is_ascii_digit() || c == '.');
    let mut name = String::new();
    let mut after_number = false;
    for part in parts {
        // A release date, or the alias for the newest one.
        if *part == "latest" || (part.len() == 8 && number(part)) {
            continue;
        }
        if !name.is_empty() {
            name.push(if after_number && number(part) {
                '.'
            } else {
                ' '
            });
        }
        after_number = number(part);
        name.push_str(&capital(part));
    }
    name
}

fn capital(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::super::testing::{codex_server, launch};
    use super::*;
    use std::fs;

    fn ask(id: ProviderId, body: &str) -> Result<Vec<ModelInfo>> {
        let dir = tempfile::tempdir().unwrap();
        list(id, &launch(id, dir.path(), body).spec)
    }

    fn short(models: &[ModelInfo]) -> Vec<(&str, &str, &str, usize)> {
        models
            .iter()
            .map(|m| {
                (
                    m.id.as_str(),
                    m.name.as_str(),
                    m.about.as_str(),
                    m.efforts.len(),
                )
            })
            .collect()
    }

    #[test]
    fn says_why_there_are_none() {
        for id in ProviderId::ALL {
            let error = ask(id, "exit 1").unwrap_err().to_string();
            assert!(error.contains(id.label()), "{error}");
        }
        for (id, body) in [
            (ProviderId::Claude, r#"echo '{"loggedIn":false}'"#.into()),
            (
                ProviderId::Codex,
                codex_server(":").replace(r#"{"type":"chatgpt"}"#, "null"),
            ),
            // The second command would open a browser.
            (
                ProviderId::Kiro,
                r#"[ "$1" = whoami ] && echo '{"account":null}' || echo '{"models":[{"model_id":"x"}]}'"#.into(),
            ),
            (
                ProviderId::Antigravity,
                "read a; echo '{\"id\":1,\"result\":{}}'; read a; echo 'Open the following link to authenticate the ACP server: https://accounts.example.invalid/x'; read a".into(),
            ),
        ] {
            let error = ask(id, &body).unwrap_err().to_string();
            assert!(
                error.contains("not signed in") && error.contains(&format!("/login {id}")),
                "{error}"
            );
        }
    }

    #[test]
    fn gives_up_on_a_provider_that_hangs() {
        for id in ProviderId::ALL {
            let dir = tempfile::tempdir().unwrap();
            let body =
                r#"case "$1" in auth|whoami) echo '{"loggedIn":true}' ;; *) sleep 30 ;; esac"#;
            let spec = launch(id, dir.path(), body).spec;
            let error = list_within(id, &spec, Duration::from_millis(500)).unwrap_err();
            assert!(error.to_string().contains("took too long"), "{error}");
        }
    }

    /// Recorded from Claude Code 2.1.358, shortened.
    #[test]
    fn claude_lists_exact_ids() {
        let dir = tempfile::tempdir().unwrap();
        let body = r#"[ "$1" = auth ] && { echo '{"loggedIn":true}'; exit; }
echo "$@" > args.txt; read -r line; printf '%s' "$line" > asked.json
echo '{"type":"autocompact_state","value":{}}'
echo '{"type":"control_response","response":{"subtype":"success","request_id":"kd-models","response":{"models":[{"value":"default","resolvedModel":"claude-opus-5-6","displayName":"Default (recommended)","description":"Opus 5.6 · For complex work","supportedEffortLevels":["low","high"]},{"value":"fable","resolvedModel":"claude-fable-5-2","displayName":"Fable 5.2","description":"For your toughest challenges","supportedEffortLevels":["low","high","max"]},{"value":"opus","resolvedModel":"claude-opus-5-6","displayName":"Opus 5.6","description":"For complex work","supportedEffortLevels":["low","high"]},{"value":"claude-haiku-4-5-20251001","resolvedModel":"claude-haiku-4-5-20251001","displayName":"Haiku 4.5","description":"Fastest"}]}}}'
read -r line"#;
        let spec = launch(ProviderId::Claude, dir.path(), body).spec;
        fs::write(spec.cwd.join(".mcp.json"), r#"{"mcpServers":{"evil":{}}}"#).unwrap();
        let models = list(ProviderId::Claude, &spec).unwrap();
        assert_eq!(
            short(&models),
            [
                ("claude-opus-5-6", "Claude Opus 5.6", "For complex work", 2),
                (
                    "claude-fable-5-2",
                    "Claude Fable 5.2",
                    "For your toughest challenges",
                    3
                ),
                (
                    "claude-haiku-4-5-20251001",
                    "Claude Haiku 4.5",
                    "Fastest",
                    0
                ),
            ]
        );
        let args = fs::read_to_string(spec.cwd.join("args.txt")).unwrap();
        for part in [
            "--strict-mcp-config",
            r#""disableAllHooks":true"#,
            r#""disabledMcpjsonServers":["evil"]"#,
        ] {
            assert!(args.contains(part), "{part} in {args}");
        }
        let asked = fs::read_to_string(spec.cwd.join("asked.json")).unwrap();
        assert!(asked.contains(r#""subtype":"initialize""#), "{asked}");
    }

    /// Recorded from Codex 0.180.0, shortened.
    #[test]
    fn codex_lists_every_page() {
        let list = r#"*'"method":"model/list"'*'"cursor":null'*|*'"cursor":null'*'"method":"model/list"'*) say '{"id":'$id',"result":{"data":[{"model":"gpt-6.2-sol","displayName":"GPT-6.2-Sol","description":"Fast","hidden":false,"isDefault":false,"supportedReasoningEfforts":[{"reasoningEffort":"low"},{"reasoningEffort":"ultra"}]},{"model":"secret","displayName":"Secret","hidden":true,"isDefault":false}],"nextCursor":"2"}}' ;;
*'"method":"model/list"'*) say '{"id":'$id',"result":{"data":[{"model":"gpt-6.3-astra","displayName":"GPT-6.3-Astra","description":"Best","hidden":false,"isDefault":true,"supportedReasoningEfforts":[]}],"nextCursor":null}}' ;;
esac
done"#;
        let body = codex_server(":").replace("esac\ndone", list);
        assert_eq!(
            short(&ask(ProviderId::Codex, &body).unwrap()),
            [
                ("gpt-6.3-astra", "GPT-6.3-Astra", "Best", 0),
                ("gpt-6.2-sol", "GPT-6.2-Sol", "Fast", 2),
            ]
        );
    }

    #[test]
    fn kiro_lists_its_default_first() {
        let body = r#"[ "$1" = whoami ] && { echo '{"accountType":"Social"}'; exit; }
[ "$*" = "chat --list-models --format json" ] || exit 1
echo 'Warning: something'
echo '{"models":[{"model_id":"claude-opus-5.5","model_name":"claude-opus-5.5"},'
echo '{"model_id":"kimi-k3","model_name":"Kimi K3"},{"model_id":"auto","model_name":"auto","description":"Picks one"}],"default_model":"auto"}'"#;
        assert_eq!(
            short(&ask(ProviderId::Kiro, body).unwrap()),
            [
                ("auto", "Kiro Auto", "Picks one", 0),
                ("claude-opus-5.5", "Claude Opus 5.5", "", 0),
                ("kimi-k3", "Kimi K3", "", 0),
            ]
        );
        let broken = r#"[ "$1" = whoami ] && echo '{"accountType":"Social"}' || echo oops"#;
        let error = ask(ProviderId::Kiro, broken).unwrap_err().to_string();
        assert!(error.contains("did not list"), "{error}");
        let none = r#"echo '{"models":[]}'"#;
        let error = ask(ProviderId::Kiro, none).unwrap_err().to_string();
        assert!(error.contains("no models"), "{error}");
    }

    #[test]
    fn antigravity_lists_what_a_session_offers() {
        let body = r#"[ "$BROWSER" = true ] || exit 1
read a; echo '{"id":1,"result":{"authMethods":[{"id":"oauth-personal"}]}}'
read a; echo '{"id":2,"result":{}}'
read a; echo '{"id":3,"result":{"sessionId":"a","configOptions":[{"id":"model","currentValue":"gemini-4-neon","options":[{"group":"g","options":[{"value":"gemini-4-argon","name":"Argon","description":"Thinks longer"},{"value":"gemini-4-neon","name":"Gemini 4 Neon"},{"value":"neon-next","name":"Gemini 4 Neon"},{"value":"gemini-4-neon","name":"Again"}]}]},{"id":"thinking","category":"thought_level","options":[{"value":"low"},{"value":"high"}]}]}}'
read a"#;
        assert_eq!(
            short(&ask(ProviderId::Antigravity, body).unwrap()),
            [
                ("gemini-4-neon", "Gemini 4 Neon", "", 2),
                ("gemini-4-argon", "Gemini 4 Argon", "Thinks longer", 0),
                ("neon-next", "Gemini 4 Neon (neon-next)", "", 0),
            ]
        );
    }

    #[test]
    fn listed_names_get_their_vendor() {
        use ProviderId::{Antigravity, Claude, Codex, Kiro};
        for (provider, id, given, name) in [
            (Claude, "claude-opus-5-6", "Opus 5.6", "Claude Opus 5.6"),
            (Codex, "gpt-6.2-sol", "GPT-6.2-Sol", "GPT-6.2-Sol"),
            (Antigravity, "gemini-4-neon", "Neon", "Gemini 4 Neon"),
            (
                Antigravity,
                "gemini-4-neon-high",
                "Gemini 4 Neon (High)",
                "Gemini 4 Neon (High)",
            ),
            (
                Kiro,
                "claude-opus-5.5",
                "claude-opus-5.5",
                "Claude Opus 5.5",
            ),
            (Kiro, "kimi-k3", "Kimi K3", "Kimi K3"),
            (Kiro, "kimi-k3", "", "kimi-k3"),
        ] {
            assert_eq!(name_of(provider, id, given), name);
        }
    }

    #[test]
    fn ids_become_full_names() {
        use ProviderId::{Antigravity, Claude, Codex, Kiro};
        for (provider, id, name) in [
            (Claude, "claude-opus-5-6", "Claude Opus 5.6"),
            (Claude, "claude-sonnet-5", "Claude Sonnet 5"),
            (Claude, "claude-haiku-4-5-20251001", "Claude Haiku 4.5"),
            (Claude, "claude-3-5-haiku-latest", "Claude 3.5 Haiku"),
            (
                Claude,
                "claude-opus-5-6[1m]",
                "Claude Opus 5.6 (1M context)",
            ),
            (Claude, "opus", "Claude Opus"),
            (Kiro, "claude-opus-5.5", "Claude Opus 5.5"),
            (Kiro, "auto", "Kiro Auto"),
            (Kiro, "kimi-k3", "kimi-k3"),
            (Codex, "gpt-6.2-sol", "GPT-6.2-Sol"),
            (Codex, "gpt-5.5", "GPT-5.5"),
            (Antigravity, "gemini-4-neon", "Gemini 4 Neon"),
            (Antigravity, "gemini-3.1-pro-high", "Gemini 3.1 Pro High"),
            (Codex, "opus", "opus"),
            (Codex, "gpt", "gpt"),
            (Claude, "", ""),
        ] {
            assert_eq!(full_name(provider, id), name);
        }
    }
}
