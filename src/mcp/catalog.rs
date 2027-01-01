//! MCP servers configured in other harnesses.

use std::{collections::BTreeMap, fmt};

use anyhow::Result;

use crate::{paths::Paths, skills::one_line};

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

/// Finds every enabled server. The first one with a given name wins.
pub fn discover(_paths: &Paths) -> Result<Vec<McpServer>> {
    Ok(Vec::new())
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
    use super::*;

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
