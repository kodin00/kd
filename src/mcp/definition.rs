//! Turns one raw config entry into a [`Transport`].

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde_json::Value;

use super::catalog::Transport;

/// An environment lookup, injected so tests never touch the real environment.
pub(super) type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Reads an entry as written. Every harness uses the same shape with different key names.
///
/// Errors never quote values: they can be tokens.
pub(super) fn parse(raw: &Value) -> Result<Transport> {
    let text = |key: &str| {
        raw[key]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .map(String::from)
    };
    if let Some(command) = text("command") {
        return Ok(Transport::Stdio {
            command,
            args: list(raw, "args")?,
            env: table(raw, "env")?,
        });
    }
    if let Some(url) = ["httpUrl", "serverUrl", "url"].into_iter().find_map(text) {
        let mut headers = table(raw, "headers")?;
        headers.extend(table(raw, "http_headers")?);
        return Ok(Transport::Http { url, headers });
    }
    bail!("needs a `command` or a `url`")
}

/// Codex names the variables that hold a header instead of writing `${VAR}`.
pub(super) fn add_codex_headers(
    raw: &Value,
    transport: &mut Transport,
    env: Env,
    missing: &mut Vec<String>,
) -> Result<()> {
    let Transport::Http { headers, .. } = transport else {
        return Ok(());
    };
    let mut read = |variable: &str| {
        let value = env(variable);
        if value.is_none() {
            missing.push(variable.to_string());
        }
        value
    };
    for (header, variable) in table(raw, "env_http_headers")? {
        if let Some(value) = read(&variable) {
            headers.insert(header, value);
        }
    }
    if let Some(token) = raw["bearer_token_env_var"].as_str().and_then(read) {
        headers.insert("Authorization".into(), format!("Bearer {token}"));
    }
    Ok(())
}

/// Fills in `${VAR}` and `${VAR:-default}`. Like Claude Code, an unset variable without a default
/// stays as written; its name lands in `missing`.
pub(super) fn expand(transport: Transport, env: Env, missing: &mut Vec<String>) -> Transport {
    rewrite(transport, &mut |text| {
        substitute(text, |name, default| {
            let value = env(name).or_else(|| default.map(String::from));
            if value.is_none() {
                missing.push(name.to_string());
            }
            value
        })
    })
}

/// The variables a definition would read, sorted. Worth knowing before trusting it.
pub(super) fn references(transport: &Transport) -> Vec<String> {
    let mut names = Vec::new();
    rewrite(transport.clone(), &mut |text| {
        substitute(text, |name, _| {
            names.push(name.to_string());
            None
        })
    });
    names.sort();
    names.dedup();
    names
}

fn rewrite(transport: Transport, edit: &mut dyn FnMut(&str) -> String) -> Transport {
    let values = |map: BTreeMap<String, String>, edit: &mut dyn FnMut(&str) -> String| {
        map.into_iter()
            .map(|(key, value)| (key, edit(&value)))
            .collect()
    };
    match transport {
        Transport::Stdio { command, args, env } => Transport::Stdio {
            command: edit(&command),
            args: args.iter().map(|arg| edit(arg)).collect(),
            env: values(env, edit),
        },
        Transport::Http { url, headers } => Transport::Http {
            url: edit(&url),
            headers: values(headers, edit),
        },
    }
}

/// Replaces each `${name}` or `${name:-default}` that `value` answers. Results are not expanded
/// again, so a variable cannot pull in another one.
fn substitute(text: &str, mut value: impl FnMut(&str, Option<&str>) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("${") {
        out.push_str(before);
        let Some((inner, tail)) = after.split_once('}') else {
            rest = &rest[before.len()..];
            break;
        };
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        match is_variable(name).then(|| value(name, default)).flatten() {
            Some(value) => out.push_str(&value),
            None => out.extend(["${", inner, "}"]),
        }
        rest = tail;
    }
    out + rest
}

fn is_variable(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn list(raw: &Value, key: &str) -> Result<Vec<String>> {
    match &raw[key] {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => items.iter().map(|item| scalar(item, key)).collect(),
        _ => bail!("`{key}` must be a list"),
    }
}

fn table(raw: &Value, key: &str) -> Result<BTreeMap<String, String>> {
    match &raw[key] {
        Value::Null => Ok(BTreeMap::new()),
        Value::Object(entries) => entries
            .iter()
            .map(|(name, value)| Ok((name.clone(), scalar(value, key)?)))
            .collect(),
        _ => bail!("`{key}` must be a table"),
    }
}

fn scalar(value: &Value, key: &str) -> Result<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Number(_) | Value::Bool(_) => Ok(value.to_string()),
        _ => bail!("`{key}` may only hold text, numbers and booleans"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn env(name: &str) -> Option<String> {
        match name {
            "TOKEN" => Some("s3cret".into()),
            "NESTED" => Some("${TOKEN}".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    fn map(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect()
    }

    fn http(url: &str, headers: &[(&str, &str)]) -> Transport {
        Transport::Http {
            url: url.into(),
            headers: map(headers),
        }
    }

    #[test]
    fn reads_commands() {
        let raw = json!({ "command": "npx", "args": ["-y", 8080, true], "env": { "PORT": 1 } });
        let want = Transport::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "8080".into(), "true".into()],
            env: map(&[("PORT", "1")]),
        };
        assert!(parse(&raw).unwrap() == want);
    }

    #[test]
    fn reads_every_spelling_of_a_url() {
        for key in ["url", "serverUrl", "httpUrl"] {
            let raw = json!({ key: "https://x", "headers": { "A": "1" }, "command": "" });
            assert!(parse(&raw).unwrap() == http("https://x", &[("A", "1")]));
        }
        let codex = json!({ "url": "https://x", "http_headers": { "B": "2" } });
        assert!(parse(&codex).unwrap() == http("https://x", &[("B", "2")]));
    }

    #[test]
    fn errors_do_not_quote_values() {
        for raw in [
            json!({}),
            json!("hunter2"),
            json!({ "command": "x", "args": "hunter2" }),
            json!({ "command": "x", "args": [["hunter2"]] }),
            json!({ "command": "x", "env": ["hunter2"] }),
            json!({ "url": "x", "headers": { "A": null } }),
            json!({ "url": "x", "http_headers": "hunter2" }),
        ] {
            let error = parse(&raw).unwrap_err().to_string();
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn substitutes_like_claude() {
        let mut missing = Vec::new();
        let mut run = |text: &str| {
            let Transport::Http { url, .. } = expand(http(text, &[]), &env, &mut missing) else {
                unreachable!()
            };
            url
        };
        for (text, want) in [
            ("a ${TOKEN}/${TOKEN}!", "a s3cret/s3cret!"),
            ("${NOPE:-https://d}", "https://d"),
            ("${TOKEN:-d}", "s3cret"),
            ("${EMPTY:-d}", ""),
            ("${NESTED}", "${TOKEN}"),
            ("${NOPE}", "${NOPE}"),
            ("${not a var} $TOKEN", "${not a var} $TOKEN"),
            ("x${TOKEN", "x${TOKEN"),
        ] {
            assert_eq!(run(text), want);
        }
        assert_eq!(missing, ["NOPE"]);
    }

    #[test]
    fn every_field_is_expanded_and_referenced() {
        let stdio = Transport::Stdio {
            command: "${A}".into(),
            args: vec!["${B:-hunter2}".into(), "${A}".into()],
            env: map(&[("X", "${C}")]),
        };
        assert_eq!(references(&stdio), ["A", "B", "C"]);
        assert_eq!(references(&http("${U}", &[("X", "${H}")])), ["H", "U"]);
        let want = http("s3cret", &[("X", "s3cret")]);
        let raw = http("${TOKEN}", &[("X", "${TOKEN}")]);
        assert!(expand(raw, &env, &mut Vec::new()) == want);
    }

    #[test]
    fn codex_headers_come_from_named_variables() {
        let raw = json!({
            "url": "https://x",
            "env_http_headers": { "X-Key": "TOKEN", "X-No": "NOPE" },
            "bearer_token_env_var": "TOKEN",
        });
        let mut missing = Vec::new();
        let mut transport = parse(&raw).unwrap();
        add_codex_headers(&raw, &mut transport, &env, &mut missing).unwrap();
        let headers = [("X-Key", "s3cret"), ("Authorization", "Bearer s3cret")];
        assert!(transport == http("https://x", &headers));
        assert_eq!(missing, ["NOPE"]);

        let raw = json!({ "command": "x", "bearer_token_env_var": "TOKEN" });
        let mut transport = parse(&raw).unwrap();
        add_codex_headers(&raw, &mut transport, &env, &mut missing).unwrap();
        assert!(transport == parse(&raw).unwrap());
    }
}
