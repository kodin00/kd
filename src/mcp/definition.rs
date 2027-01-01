//! Turns one raw config entry into a [`Transport`].

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde_json::Value;

use super::catalog::Transport;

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
}
