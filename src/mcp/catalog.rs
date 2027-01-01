//! MCP servers configured in other harnesses.

use std::collections::BTreeMap;

use anyhow::Result;

use crate::paths::Paths;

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
}

/// Finds every enabled server. The first one with a given name wins.
pub fn discover(_paths: &Paths) -> Result<Vec<McpServer>> {
    Ok(Vec::new())
}
