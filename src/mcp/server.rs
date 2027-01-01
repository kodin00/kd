//! kd's own MCP server. This is how an orchestrator from one vendor hires workers from another.
//!
//! Each provider starts `kd bridge <socket>` as a plain stdio MCP server. The bridge only copies
//! bytes to a Unix socket in a private directory; the protocol is handled here, inside the kd that
//! owns the session.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use anyhow::{Context, Result};
use serde_json::{Value, json};

const PROTOCOL: &str = "2025-06-18";
const KNOWN_PROTOCOLS: [&str; 4] = ["2024-11-05", "2025-03-26", PROTOCOL, "2025-11-25"];
const MAX_MESSAGE: u64 = 8 * 1024 * 1024;

/// One tool as MCP describes it.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
    pub read_only: bool,
}

/// A set of tools to serve.
pub trait Tools: Send + Sync + 'static {
    fn list(&self) -> Vec<Tool>;
    /// Errors are shown to the calling model, so they should say what to do next.
    fn call(&self, name: &str, arguments: &Value) -> Result<String>;
}

/// Serves `tools` on a new socket until the process ends.
pub fn listen(socket: &Path, tools: Arc<dyn Tools>) -> Result<()> {
    let listener = UnixListener::bind(socket)
        .with_context(|| format!("could not listen on {}", socket.display()))?;
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tools = Arc::clone(&tools);
            thread::spawn(move || {
                if let Ok(reader) = stream.try_clone() {
                    converse(reader, stream, &tools);
                }
            });
        }
    });
    Ok(())
}

/// Speaks MCP until the other side hangs up. Calls run side by side, because one of them waits for
/// workers.
pub fn converse(reader: impl Read, writer: impl Write + Send + 'static, tools: &Arc<dyn Tools>) {
    let writer = Arc::new(Mutex::new(writer));
    let mut reader = BufReader::new(reader);
    loop {
        let mut line = Vec::new();
        match reader
            .by_ref()
            .take(MAX_MESSAGE)
            .read_until(b'\n', &mut line)
        {
            Ok(read) if read > 0 => {}
            _ => return,
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        // Notifications need no answer.
        let (Some(id), Some(method)) = (message.get("id").cloned(), message["method"].as_str())
        else {
            continue;
        };
        let params = message["params"].clone();
        if method == "tools/call" {
            let (tools, writer) = (Arc::clone(tools), Arc::clone(&writer));
            thread::spawn(move || {
                let name = params["name"].as_str().unwrap_or_default();
                let (text, failed) = match tools.call(name, &params["arguments"]) {
                    Ok(text) => (text, false),
                    Err(error) => (format!("{error:#}"), true),
                };
                let result =
                    json!({"content": [{"type": "text", "text": text}], "isError": failed});
                respond(
                    &writer,
                    &json!({"jsonrpc": "2.0", "id": id, "result": result}),
                );
            });
            continue;
        }
        let answer = match method {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or(PROTOCOL);
                let version = if KNOWN_PROTOCOLS.contains(&asked) {
                    asked
                } else {
                    PROTOCOL
                };
                json!({"result": {
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "kd", "version": env!("CARGO_PKG_VERSION")},
                }})
            }
            "ping" => json!({"result": {}}),
            "tools/list" => {
                json!({"result": {"tools": tools.list().iter().map(describe).collect::<Vec<_>>()}})
            }
            _ => json!({"error": {"code": -32601, "message": format!("unknown method {method}")}}),
        };
        let mut reply = json!({"jsonrpc": "2.0", "id": id});
        for (key, value) in answer.as_object().into_iter().flatten() {
            reply[key] = value.clone();
        }
        respond(&writer, &reply);
    }
}

fn describe(tool: &Tool) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "inputSchema": tool.schema,
        "annotations": {"readOnlyHint": tool.read_only, "destructiveHint": !tool.read_only, "openWorldHint": false},
    })
}

fn respond(writer: &Mutex<impl Write>, message: &Value) {
    let mut writer = writer.lock().unwrap_or_else(PoisonError::into_inner);
    // A caller that hung up no longer wants the answer.
    let _ = writeln!(writer, "{message}").and_then(|()| writer.flush());
}

/// Connects stdio to a kd socket. This is all `kd bridge` does.
pub fn bridge(
    socket: &Path,
    input: impl Read + Send + 'static,
    mut output: impl Write,
) -> Result<()> {
    let stream =
        UnixStream::connect(socket).context("the kd session behind this bridge has ended")?;
    let mut upstream = stream.try_clone()?;
    thread::spawn(move || {
        let mut input = input;
        let _ = io::copy(&mut input, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Write);
    });
    let mut stream = stream;
    let mut buffer = [0; 16 * 1024];
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        output.write_all(&buffer[..read])?;
        output.flush()?;
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::time::Duration;

    struct Echo;

    impl Tools for Echo {
        fn list(&self) -> Vec<Tool> {
            vec![Tool {
                name: "echo",
                description: "Says it back.",
                schema: json!({"type": "object"}),
                read_only: true,
            }]
        }

        fn call(&self, name: &str, arguments: &Value) -> Result<String> {
            match name {
                "echo" => Ok(arguments["text"].as_str().unwrap_or_default().to_string()),
                "slow" => {
                    thread::sleep(Duration::from_millis(300));
                    Ok("slow".into())
                }
                other => anyhow::bail!("no tool `{other}`"),
            }
        }
    }

    /// A minimal MCP client for tests of anything that serves tools.
    pub struct Client {
        stream: BufReader<UnixStream>,
        id: u64,
    }

    impl Client {
        pub fn connect(socket: &Path) -> Self {
            Self {
                stream: BufReader::new(UnixStream::connect(socket).unwrap()),
                id: 0,
            }
        }

        pub fn send(&mut self, method: &str, params: Value) {
            self.id += 1;
            let message =
                json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
            writeln!(self.stream.get_mut(), "{message}").unwrap();
        }

        pub fn read(&mut self) -> Value {
            let mut line = String::new();
            self.stream.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }

        /// Calls a tool and returns its text, or its error text.
        pub fn call(&mut self, name: &str, arguments: Value) -> Result<String, String> {
            self.send("tools/call", json!({"name": name, "arguments": arguments}));
            let result = self.read()["result"].clone();
            let text = result["content"][0]["text"].as_str().unwrap().to_string();
            if result["isError"] == true {
                Err(text)
            } else {
                Ok(text)
            }
        }
    }

    fn served() -> (tempfile::TempDir, std::path::PathBuf) {
        crate::process::tests::survive_closed_pipes();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        listen(&socket, Arc::new(Echo)).unwrap();
        (dir, socket)
    }

    #[test]
    fn speaks_mcp() {
        let (_dir, socket) = served();
        let mut client = Client::connect(&socket);
        writeln!(
            client.stream.get_mut(),
            "garbage\n{{\"method\":\"notifications/initialized\"}}"
        )
        .unwrap();
        for (asked, given) in [("2025-11-25", "2025-11-25"), ("2099-01-01", PROTOCOL)] {
            client.send("initialize", json!({"protocolVersion": asked}));
            assert_eq!(client.read()["result"]["protocolVersion"], given);
        }
        client.send("ping", json!({}));
        assert_eq!(client.read()["result"], json!({}));
        client.send("tools/list", json!({}));
        let tool = &client.read()["result"]["tools"][0];
        assert_eq!(
            (&tool["name"], &tool["annotations"]["readOnlyHint"]),
            (&json!("echo"), &json!(true))
        );
        client.send("server/discover", json!({}));
        assert_eq!(client.read()["error"]["code"], -32601);
        assert_eq!(
            client.call("echo", json!({"text": "halo"})),
            Ok("halo".into())
        );
        assert_eq!(client.call("nope", json!({})), Err("no tool `nope`".into()));
    }

    #[test]
    fn a_slow_call_does_not_block_others() {
        let (_dir, socket) = served();
        let mut client = Client::connect(&socket);
        client.send("tools/call", json!({"name": "slow"}));
        client.send("ping", json!({}));
        assert_eq!(client.read()["id"], 2);
        assert_eq!(client.read()["id"], 1);
    }

    #[test]
    fn the_bridge_copies_both_ways() {
        let (_dir, socket) = served();
        let mut output = Vec::new();
        bridge(
            &socket,
            &b"{\"id\":1,\"method\":\"ping\"}\n"[..],
            &mut output,
        )
        .unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap()["id"], 1);
        assert!(bridge(Path::new("/no/socket"), io::empty(), io::sink()).is_err());
    }
}
