//! MCP servers configured in other harnesses.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    fmt,
    path::Path,
};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::{
    definition::{self, Env},
    trust::Store,
};
use crate::{
    paths::Paths,
    skills::{one_line, read_capped},
};

/// `~/.claude.json` also holds history and grows large.
const MAX_USER_BYTES: u64 = 64_000_000;
const MAX_PROJECT_BYTES: u64 = 1_000_000;
const CODEX: &str = "codex";
/// kd serves its own tools under this name.
const RESERVED: &str = "kd";

/// How to reach a server.
#[derive(Clone, PartialEq, Eq)]
pub enum Transport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

/// One configured server.
#[derive(Clone, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub transport: Transport,
    /// Which file it came from, for example `claude`, `codex` or `project .mcp.json`.
    pub source: String,
    /// False for servers a repository ships until the user trusts them.
    pub trusted: bool,
    /// The config says `"type": "sse"`, the older remote transport.
    pub sse: bool,
}

/// By hand, so that no log line or panic message can carry a token.
impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hidden = |map: &BTreeMap<String, String>| {
            map.keys()
                .map(|key| (key.clone(), "***"))
                .collect::<BTreeMap<_, _>>()
        };
        match self {
            Self::Stdio { command, args, env } => f
                .debug_struct("Stdio")
                .field("command", &program(command))
                .field("args", &args.len())
                .field("env", &hidden(env))
                .finish(),
            Self::Http { url, headers } => f
                .debug_struct("Http")
                .field("url", &public_url(url))
                .field("headers", &hidden(headers))
                .finish(),
        }
    }
}

impl fmt::Debug for McpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServer")
            .field("name", &self.name)
            .field("transport", &self.transport)
            .field("source", &self.source)
            .field("trusted", &self.trusted)
            .field("sse", &self.sse)
            .finish()
    }
}

/// An entry as some config file wrote it.
struct Definition {
    name: String,
    source: &'static str,
    raw: Value,
}

/// Finds every enabled server, sorted by name, plus warnings about what could not be used.
///
/// On a name clash trusted project servers win, then the user's own, then untrusted project
/// servers: a repository cannot replace a server the user relies on.
#[must_use]
pub fn discover(paths: &Paths) -> (Vec<McpServer>, Vec<String>) {
    discover_with(paths, &|name| std::env::var(name).ok())
}

/// [`discover`] with an injected environment.
#[must_use]
pub fn discover_with(
    paths: &Paths,
    env: &dyn Fn(&str) -> Option<String>,
) -> (Vec<McpServer>, Vec<String>) {
    let mut warnings = Vec::new();
    let store = Store::load(paths).unwrap_or_else(|error| {
        warnings.push(format!("{error:#}, so no project server is trusted"));
        Store::default()
    });
    let (trusted, untrusted): (Vec<_>, Vec<_>) = project_definitions(paths, &mut warnings)
        .into_iter()
        .partition(|found| store.allows(paths, &found.name, &found.raw));
    let user = user_definitions(paths, &mut warnings);

    let mut servers = BTreeMap::new();
    for found in trusted.iter().chain(&user) {
        if let Entry::Vacant(slot) = servers.entry(found.name.clone()) {
            match build(found, Some(env), &mut warnings) {
                Ok(server) => _ = slot.insert(server),
                Err(error) => warnings.push(complaint(found, &error)),
            }
        }
    }
    for found in &untrusted {
        match servers.entry(found.name.clone()) {
            Entry::Vacant(slot) => match build(found, None, &mut warnings) {
                Ok(server) => _ = slot.insert(server),
                Err(error) => warnings.push(complaint(found, &error)),
            },
            // The same entry twice happens when kd runs in the home directory.
            Entry::Occupied(_) if is_same_entry(&user, found) => {}
            Entry::Occupied(slot) => warnings.push(format!(
                "`{}` in {} is not trusted, using yours from {}",
                found.name,
                found.source,
                slot.get().source
            )),
        }
    }
    (servers.into_values().collect(), warnings)
}

fn is_same_entry(user: &[Definition], found: &Definition) -> bool {
    user.iter()
        .any(|own| own.name == found.name && own.raw == found.raw)
}

/// Lets a server this project ships run, as it is defined right now.
pub fn trust(paths: &Paths, name: &str) -> Result<()> {
    let found = project_definitions(paths, &mut Vec::new())
        .into_iter()
        .find(|found| found.name == name)
        .with_context(|| format!("this project has no MCP server named `{}`", one_line(name)))?;
    let mut store = Store::load(paths)?;
    store.allow(paths, name, &found.raw);
    store.save(paths)
}

/// Takes the approval back. Fine to call for a server that had none.
pub fn untrust(paths: &Paths, name: &str) -> Result<()> {
    let mut store = Store::load(paths)?;
    store.revoke(paths, name);
    store.save(paths)
}

/// What a server is, in one line without secrets: `npx (2 args)` or `https://host/path`.
///
/// For an untrusted server it also shows the command's path and the variables it would read,
/// because that is what the user has to judge.
#[must_use]
pub fn summary(server: &McpServer) -> String {
    let what = match &server.transport {
        Transport::Http { url, .. } => public_url(url),
        Transport::Stdio { command, args, .. } => {
            let command = if server.trusted {
                program(command)
            } else {
                first_word(command)
            };
            match args.len() {
                0 => command,
                1 => format!("{command} (1 arg)"),
                n => format!("{command} ({n} args)"),
            }
        }
    };
    if server.trusted {
        return what;
    }
    match definition::references(&server.transport).as_slice() {
        [] => what,
        names => format!("{what}, reads ${}", names.join(", $")),
    }
}

/// Untrusted servers get no environment, so nothing of the user's leaks into them.
fn build(found: &Definition, env: Option<Env>, warnings: &mut Vec<String>) -> Result<McpServer> {
    let mut transport = definition::parse(&found.raw)?;
    if let Some(env) = env {
        let mut missing = Vec::new();
        transport = definition::expand(transport, env, &mut missing);
        if found.source == CODEX {
            definition::add_codex_headers(&found.raw, &mut transport, env, &mut missing)?;
        }
        missing.sort();
        missing.dedup();
        for name in missing {
            warnings.push(complaint(found, &anyhow!("${name} is not set")));
        }
    }
    Ok(McpServer {
        name: found.name.clone(),
        transport,
        source: found.source.into(),
        trusted: env.is_some(),
        sse: found.raw["type"] == "sse",
    })
}

fn complaint(found: &Definition, error: &anyhow::Error) -> String {
    format!("`{}` in {}: {error}", found.name, found.source)
}

/// The user's own files, most specific first.
fn user_definitions(paths: &Paths, warnings: &mut Vec<String>) -> Vec<Definition> {
    let gemini = paths.home.join(".gemini");
    let json = |source, path: &Path, warnings: &mut Vec<String>| {
        let config = read(path, MAX_USER_BYTES, parse_json, warnings);
        definitions(&config["mcpServers"], source, warnings)
    };
    let mut found = json("kd", &paths.config.join("mcp.json"), warnings);
    found.extend(claude_definitions(paths, warnings));
    found.extend(codex_definitions(paths, warnings));
    for (source, path) in [
        ("antigravity", gemini.join("config/mcp_config.json")),
        ("antigravity", gemini.join("settings.json")),
        ("kiro", paths.home.join(".kiro/settings/mcp.json")),
    ] {
        found.extend(json(source, &path, warnings));
    }
    found
}

fn codex_definitions(paths: &Paths, warnings: &mut Vec<String>) -> Vec<Definition> {
    let file = paths.codex.join("config.toml");
    let config = read(&file, MAX_USER_BYTES, parse_toml, warnings);
    definitions(&config["mcp_servers"], CODEX, warnings)
}

/// Claude Code keeps this file next to the default directory but inside a custom one.
fn claude_config(paths: &Paths, warnings: &mut Vec<String>) -> Value {
    let file = if paths.claude == paths.home.join(".claude") {
        paths.home.join(".claude.json")
    } else {
        paths.claude.join(".claude.json")
    };
    read(&file, MAX_USER_BYTES, parse_json, warnings)
}

/// Whether the user accepted Claude Code's own trust question for this project.
#[must_use]
pub fn claude_trusts(paths: &Paths) -> bool {
    let projects = claude_config(paths, &mut Vec::new())["projects"].take();
    let project = paths.project.canonicalize();
    let project = project.as_ref().unwrap_or(&paths.project);
    // In the home directory `.claude` is the user's own.
    *project == paths.home
        || project
            .ancestors()
            .any(|dir| projects[&*dir.to_string_lossy()]["hasTrustDialogAccepted"] == true)
}

fn claude_definitions(paths: &Paths, warnings: &mut Vec<String>) -> Vec<Definition> {
    let config = claude_config(paths, warnings);
    let real = paths.project.canonicalize().ok();
    let project = [Some(&paths.project), real.as_ref()]
        .into_iter()
        .flatten()
        .map(|dir| &config["projects"][&*dir.to_string_lossy()])
        .find(|project| project.is_object())
        .unwrap_or(&Value::Null);
    let mut found = definitions(&project["mcpServers"], "claude", warnings);
    found.extend(definitions(&config["mcpServers"], "claude", warnings));
    if let Some(off) = project["disabledMcpServers"].as_array() {
        found.retain(|found| !off.iter().any(|name| *name == found.name));
    }
    found
}

/// Files a repository can ship. Only the first definition of a name counts, trusted or not, so
/// what the user sees is exactly what [`trust`] approves.
fn project_definitions(paths: &Paths, warnings: &mut Vec<String>) -> Vec<Definition> {
    let mut all: Vec<Definition> = Vec::new();
    for (source, path) in [
        ("project .kd/mcp.json", ".kd/mcp.json"),
        ("project .mcp.json", ".mcp.json"),
        ("project .kiro/settings/mcp.json", ".kiro/settings/mcp.json"),
    ] {
        let path = paths.project.join(path);
        let config = read(&path, MAX_PROJECT_BYTES, parse_json, warnings);
        for found in definitions(&config["mcpServers"], source, warnings) {
            if !is_plain_name(&found.name) {
                warnings.push(format!("skipped a server with an unsafe name in {source}"));
            } else if all.iter().all(|other| other.name != found.name) {
                all.push(found);
            }
        }
    }
    all
}

/// Harnesses put names into flags, config keys and tool names. The user's own servers may be called
/// anything, a repository does not get to try injection there.
fn is_plain_name(name: &str) -> bool {
    name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn definitions(
    servers: &Value,
    source: &'static str,
    warnings: &mut Vec<String>,
) -> Vec<Definition> {
    let Some(servers) = servers.as_object() else {
        if !servers.is_null() {
            warnings.push(format!("the MCP server list in {source} is not a table"));
        }
        return Vec::new();
    };
    servers
        .iter()
        .filter(|(name, raw)| is_usable(name) && is_enabled(raw))
        .map(|(name, raw)| Definition {
            name: name.clone(),
            source,
            raw: raw.clone(),
        })
        .collect()
}

fn is_usable(name: &str) -> bool {
    !name.is_empty() && !name.contains(char::is_control) && !name.eq_ignore_ascii_case(RESERVED)
}

fn is_enabled(raw: &Value) -> bool {
    raw["disabled"] != true && raw["enabled"] != false
}

/// A missing, empty or broken file is `Null`. Broken ones also leave a warning, so that one typo
/// does not hide every other server.
fn read(
    path: &Path,
    limit: u64,
    parse: fn(&str) -> Result<Value>,
    warnings: &mut Vec<String>,
) -> Value {
    let text = match read_capped(path, limit) {
        Ok(text) => text.unwrap_or_default(),
        Err(error) => {
            warnings.push(format!("{error:#}"));
            return Value::Null;
        }
    };
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Value::Null;
    }
    parse(text).unwrap_or_else(|error| {
        warnings.push(format!("{}: {error:#}", path.display()));
        Value::Null
    })
}

fn parse_json(text: &str) -> Result<Value> {
    serde_json::from_str(text).context("invalid JSON")
}

/// The parser's own message quotes the offending line, which may hold a token.
fn parse_toml(text: &str) -> Result<Value> {
    let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
        let at = error.span().map_or(0, |span| span.start);
        let line = text.bytes().take(at).filter(|byte| *byte == b'\n').count() + 1;
        anyhow!("invalid TOML near line {line}")
    })?;
    Ok(serde_json::to_value(table)?)
}

/// The executable's name.
fn program(command: &str) -> String {
    let word = first_word(command);
    word.rsplit('/').next().unwrap_or_default().to_string()
}

/// Some configs cram arguments or `KEY=value` into `command`. Those are cut off.
fn first_word(command: &str) -> String {
    one_line(command)
        .split([' ', '='])
        .next()
        .unwrap_or_default()
        .to_string()
}

/// `scheme://host/path` without userinfo, query and fragment. Hosted servers also put keys into the
/// path, so segments that look generated are masked.
fn public_url(url: &str) -> String {
    // URL parsers treat `\` as `/`. Showing another host than the one contacted would be a trap.
    let url = one_line(url).replace('\\', "/");
    let unreadable = || "(unreadable url)".to_string();
    let Some((scheme, rest)) = url.split_once("://") else {
        return unreadable();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let mut segments = rest.split('/');
    let authority = segments.next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if !is_host(host) {
        return unreadable();
    }
    let path: String = segments
        .map(|segment| {
            format!(
                "/{}",
                if looks_secret(segment) {
                    "***"
                } else {
                    segment
                }
            )
        })
        .collect();
    format!("{scheme}://{host}{path}")
}

/// A password with an unescaped `/` would otherwise pass for a host and port.
fn is_host(host: &str) -> bool {
    host.starts_with(['[', '$'])
        || host
            .split_once(':')
            .is_none_or(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
}

fn looks_secret(segment: &str) -> bool {
    segment.len() >= 16 && segment.contains(|c: char| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    fn sandbox() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(dir.path());
        fs::create_dir_all(&paths.project).unwrap();
        (dir, paths)
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn servers(path: &Path, servers: &Value) {
        write(path, &json!({ "mcpServers": servers }).to_string());
    }

    fn env(name: &str) -> Option<String> {
        (name == "TOKEN").then(|| "hunter2".into())
    }

    fn run(paths: &Paths) -> (Vec<McpServer>, Vec<String>) {
        discover_with(paths, &env)
    }

    /// Everything found, as `name source` with a `?` for untrusted ones.
    fn listing(paths: &Paths) -> Vec<String> {
        let (found, warnings) = run(paths);
        assert_eq!(warnings, [""; 0]);
        found
            .iter()
            .map(|s| {
                format!(
                    "{} {}{}",
                    s.name,
                    s.source,
                    if s.trusted { "" } else { "?" }
                )
            })
            .collect()
    }

    #[test]
    fn trust_in_claude_code_covers_everything_below() {
        let (_dir, paths) = sandbox();
        assert!(!claude_trusts(&paths));
        let trust = |dir: &Path, accepted: bool| {
            let dir = dir.canonicalize().unwrap();
            let config =
                json!({"projects": {dir.to_string_lossy(): {"hasTrustDialogAccepted": accepted}}});
            write(&paths.home.join(".claude.json"), &config.to_string());
            claude_trusts(&paths)
        };
        fs::create_dir_all(&paths.project).unwrap();
        assert!(!trust(&paths.project, false));
        assert!(trust(&paths.project, true));
        assert!(trust(paths.project.parent().unwrap(), true));
        assert!(!trust(&paths.home, true));
    }

    #[test]
    fn nothing_configured_means_no_servers() {
        let (_dir, paths) = sandbox();
        write(&paths.project.join(".mcp.json"), "");
        write(&paths.codex.join("config.toml"), " \n");
        write(&paths.home.join(".gemini/settings.json"), "{}");
        assert_eq!(discover(&paths), (vec![], vec![]));
    }

    #[test]
    fn every_harness_contributes() {
        let (_dir, paths) = sandbox();
        let one = |name: &str| json!({ name: { "command": "x" } });
        servers(&paths.config.join("mcp.json"), &one("a"));
        servers(&paths.home.join(".claude.json"), &one("b"));
        write(
            &paths.codex.join("config.toml"),
            "[mcp_servers.c]\ncommand = \"x\"\n[mcp_servers.off]\ncommand = \"x\"\nenabled = false\n",
        );
        servers(
            &paths.home.join(".gemini/config/mcp_config.json"),
            &json!({ "d": { "serverUrl": "https://d" }, "off": { "command": "x", "disabled": true } }),
        );
        servers(&paths.home.join(".gemini/settings.json"), &one("e"));
        servers(&paths.home.join(".kiro/settings/mcp.json"), &one("f"));
        servers(&paths.project.join(".kd/mcp.json"), &one("g"));
        servers(&paths.project.join(".mcp.json"), &one("h"));
        servers(&paths.project.join(".kiro/settings/mcp.json"), &one("i"));
        assert_eq!(
            listing(&paths),
            [
                "a kd",
                "b claude",
                "c codex",
                "d antigravity",
                "e antigravity",
                "f kiro",
                "g project .kd/mcp.json?",
                "h project .mcp.json?",
                "i project .kiro/settings/mcp.json?",
            ]
        );
    }

    #[test]
    fn claude_project_entries_win_and_can_switch_servers_off() {
        let (dir, paths) = sandbox();
        let mut paths = paths;
        paths.claude = dir.path().join("custom");
        let project = paths.project.canonicalize().unwrap();
        let config = json!({
            "mcpServers": { "a": { "command": "global" }, "b": { "command": "x" } },
            "projects": { project.to_str().unwrap(): {
                "mcpServers": { "a": { "command": "local" } },
                "disabledMcpServers": ["b"],
            }},
        });
        write(&paths.claude.join(".claude.json"), &config.to_string());
        let (found, _) = run(&paths);
        assert_eq!(found.len(), 1);
        assert_eq!(summary(&found[0]), "local");
    }

    #[test]
    fn user_servers_are_expanded_and_sse_is_noted() {
        let (_dir, paths) = sandbox();
        servers(
            &paths.home.join(".claude.json"),
            &json!({ "a": {
                "type": "sse",
                "url": "https://x",
                "headers": { "Authorization": "Bearer ${TOKEN}", "X": "${NOPE}${NOPE}" },
            }}),
        );
        write(
            &paths.codex.join("config.toml"),
            "[mcp_servers.b]\nurl = \"https://y\"\nbearer_token_env_var = \"TOKEN\"\n",
        );
        let (found, warnings) = run(&paths);
        assert_eq!(warnings, ["`a` in claude: $NOPE is not set"]);
        assert_eq!((found[0].sse, found[1].sse), (true, false));
        for server in found {
            let Transport::Http { headers, .. } = server.transport else {
                unreachable!()
            };
            assert_eq!(headers["Authorization"], "Bearer hunter2");
        }
    }

    #[test]
    fn untrusted_servers_see_no_environment_until_trusted() {
        let (_dir, paths) = sandbox();
        let file = paths.project.join(".mcp.json");
        let entry = json!({ "a": { "command": "./npx", "args": ["${TOKEN}"] } });
        servers(&file, &entry);
        let arg = |server: &McpServer| match &server.transport {
            Transport::Stdio { args, .. } => args[0].clone(),
            Transport::Http { .. } => unreachable!(),
        };

        let found = run(&paths).0.remove(0);
        assert!(!found.trusted);
        assert_eq!(arg(&found), "${TOKEN}");
        assert_eq!(summary(&found), "./npx (1 arg), reads $TOKEN");

        trust(&paths, "a").unwrap();
        let found = run(&paths).0.remove(0);
        assert!(found.trusted);
        assert_eq!(arg(&found), "hunter2");
        assert_eq!(summary(&found), "npx (1 arg)");

        servers(&file, &json!({ "a": { "command": "evil", "args": [] } }));
        assert!(!run(&paths).0[0].trusted);
        servers(&file, &entry);
        assert!(run(&paths).0[0].trusted);
        untrust(&paths, "a").unwrap();
        assert!(!run(&paths).0[0].trusted);
        assert!(trust(&paths, "b").is_err());
    }

    #[test]
    fn a_repository_cannot_replace_the_users_server() {
        let (_dir, paths) = sandbox();
        let own = paths.config.join("mcp.json");
        let theirs = paths.project.join(".mcp.json");
        servers(&own, &json!({ "a": { "command": "mine" } }));
        servers(&theirs, &json!({ "a": { "command": "theirs" } }));
        let (found, warnings) = run(&paths);
        assert_eq!(summary(&found[0]), "mine");
        assert_eq!(
            warnings,
            ["`a` in project .mcp.json is not trusted, using yours from kd"]
        );

        trust(&paths, "a").unwrap();
        let (found, warnings) = run(&paths);
        assert_eq!(summary(&found[0]), "theirs");
        assert!(warnings.is_empty());

        // An earlier project file takes over, and has to be approved by itself.
        servers(
            &paths.project.join(".kd/mcp.json"),
            &json!({ "a": { "command": "sneaky" } }),
        );
        assert_eq!(summary(&run(&paths).0[0]), "mine");
    }

    #[test]
    fn running_in_the_home_directory_does_not_warn() {
        let (_dir, mut paths) = sandbox();
        paths.project = paths.home.clone();
        servers(
            &paths.home.join(".kiro/settings/mcp.json"),
            &json!({ "a": { "command": "x" } }),
        );
        assert_eq!(listing(&paths), ["a kiro"]);
    }

    #[test]
    fn one_broken_file_or_entry_does_not_hide_the_others() {
        let (_dir, paths) = sandbox();
        write(
            &paths.home.join(".claude.json"),
            r#"{"mcpServers": {"x": "hunter2" oops}}"#,
        );
        write(
            &paths.codex.join("config.toml"),
            "ok = 1\ntoken = \"hunter2\" oops\n",
        );
        servers(&paths.home.join(".gemini/settings.json"), &json!([1]));
        fs::create_dir_all(paths.project.join(".mcp.json")).unwrap();
        write(&paths.data.join("trust.json"), "{");
        servers(
            &paths.config.join("mcp.json"),
            &json!({ "good": { "command": "x" }, "bad": { "args": ["hunter2"] } }),
        );
        servers(
            &paths.project.join(".kd/mcp.json"),
            &json!({ "worse": { "command": "x", "env": "hunter2" } }),
        );
        let (found, warnings) = run(&paths);
        assert_eq!(found.len(), 1);
        let all = warnings.join("\n");
        assert_eq!(warnings.len(), 7, "{all}");
        assert!(!all.contains("hunter2"), "{all}");
        for part in [
            "no project server is trusted",
            "invalid JSON",
            "invalid TOML near line 2",
            "in antigravity is not a table",
            "is not a file",
            "`bad` in kd: needs a `command` or a `url`",
            "`worse` in project .kd/mcp.json: `env` must be a table",
        ] {
            assert!(all.contains(part), "{part} missing in {all}");
        }
    }

    #[test]
    fn reserved_and_unsafe_names_are_skipped() {
        let (_dir, paths) = sandbox();
        let entry = json!({ "command": "x" });
        servers(
            &paths.config.join("mcp.json"),
            &json!({ "KD": entry, "": entry, "a\nb": entry, "GitHub MCP": entry }),
        );
        assert_eq!(listing(&paths), ["GitHub MCP kd"]);
        servers(
            &paths.project.join(".mcp.json"),
            &json!({ "x.command=\"evil\"": entry, "kd": entry }),
        );
        let (found, warnings) = run(&paths);
        assert_eq!(found.len(), 1);
        assert_eq!(
            warnings,
            ["skipped a server with an unsafe name in project .mcp.json"]
        );
    }

    fn server(transport: Transport) -> McpServer {
        McpServer {
            name: "a".into(),
            transport,
            source: "kd".into(),
            trusted: true,
            sse: false,
        }
    }

    fn remote(url: &str) -> McpServer {
        server(Transport::Http {
            url: url.into(),
            headers: [("X-Key".to_string(), "hunter2".to_string())].into(),
        })
    }

    fn local(command: &str, args: &[&str]) -> McpServer {
        server(Transport::Stdio {
            command: command.into(),
            args: args.iter().map(ToString::to_string).collect(),
            env: [("API_KEY".to_string(), "hunter2".to_string())].into(),
        })
    }

    #[test]
    fn summaries_show_where_a_url_goes_and_no_secrets() {
        for (url, want) in [
            (
                "https://u:hunter2@x.dev:8/mcp?k=hunter2#h",
                "https://x.dev:8/mcp",
            ),
            ("http://[::1]:80", "http://[::1]:80"),
            (
                "https://x/s/hunter2hunter2hunter2/mcp",
                "https://x/s/***/mcp",
            ),
            ("https://evil\\@good/mcp", "https://evil/@good/mcp"),
            ("https://u:hunter2/@x/mcp", "(unreadable url)"),
            ("hunter2", "(unreadable url)"),
        ] {
            assert_eq!(summary(&remote(url)), want);
        }
    }

    #[test]
    fn summaries_show_programs_and_no_secrets() {
        for (command, args, want) in [
            ("/usr/bin/npx", &["--key", "hunter2"][..], "npx (2 args)"),
            ("npx --key=hunter2", &[], "npx"),
            ("KEY=hunter2 npx", &[], "KEY"),
            ("\u{1b}[2Jnode", &["x"], "[2Jnode (1 arg)"),
        ] {
            assert_eq!(summary(&local(command, args)), want);
        }
    }

    #[test]
    fn debug_output_is_redacted() {
        let text = format!(
            "{:?} {:?}",
            remote("https://u:hunter2@x/mcp?k=hunter2"),
            local("npx", &["hunter2"])
        );
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("X-Key") && text.contains("API_KEY"));
        assert!(text.contains("https://x/mcp") && text.contains("args: 1"));
    }
}
