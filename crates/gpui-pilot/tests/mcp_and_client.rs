use gpui_pilot::client::LazySession;
use gpui_pilot::mcp::{handle_message_lazy, MCP_PROTOCOL_VERSION};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn mcp_server_works_lazily_without_running_socket() {
    let dir = TempDir::new("gp-lazy");
    let socket = dir.path().join("missing.sock");
    let out_dir = dir.path().join("out");

    let mut child = Command::new(env!("CARGO_BIN_EXE_gpui-pilot"))
        .arg("--mcp")
        .arg("--socket")
        .arg(&socket)
        .arg("--out")
        .arg(&out_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn gpui-pilot --mcp");

    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "ui_snapshot", "arguments": {} }
        }),
    ];

    {
        let mut stdin = child.stdin.take().expect("stdin");
        for req in requests {
            writeln!(stdin, "{req}").expect("write request");
        }
        stdin.flush().expect("flush stdin");
    }

    let output = child.wait_with_output().expect("wait for gpui-pilot");
    assert!(
        output.status.success(),
        "gpui-pilot exited with {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let replies: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid json reply"))
        .collect();
    assert_eq!(replies.len(), 4, "expected 4 JSON-RPC replies: {replies:?}");

    assert_eq!(replies[0]["id"], 1);
    assert_eq!(
        replies[0]["result"]["protocolVersion"],
        MCP_PROTOCOL_VERSION
    );

    assert_eq!(replies[1]["id"], 2);
    assert_eq!(replies[1]["result"], json!({}));

    assert_eq!(replies[2]["id"], 3);
    let tools = replies[2]["result"]["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 14);
    assert!(tools
        .iter()
        .any(|t| t.get("name").and_then(Value::as_str) == Some("ui_wait_for")));

    assert_eq!(replies[3]["id"], 4);
    assert_eq!(replies[3]["result"]["isError"], true);
    let text = replies[3]["result"]["content"][0]["text"]
        .as_str()
        .expect("text content");
    assert!(
        text.contains("\"ok\":false"),
        "expected ok:false in tool error text, got: {text}"
    );
}

#[test]
fn mcp_wait_for_and_reconnect_over_unix_socket() {
    let dir = TempDir::new("gp-sock");
    let socket = dir.path().join("pilot.sock");
    let out_dir = dir.path().join("out");

    let listener = UnixListener::bind(&socket).expect("bind unix socket");
    let server = thread::spawn(move || {
        // Connection 1: frame 1 has no TextInput, frame 2 has focused TextInput,
        // and the next observe closes the connection to simulate a host restart.
        let (stream1, _) = listener.accept().expect("accept conn 1");
        let mut reader1 = BufReader::new(stream1.try_clone().expect("clone conn 1"));
        let mut writer1 = stream1;
        let mut observe_count = 0usize;
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader1.read_line(&mut line).expect("read conn 1");
            if n == 0 {
                break;
            }
            let req: Value = serde_json::from_str(line.trim()).expect("parse req 1");
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let reply = if method == "hello" {
                json!({ "id": id, "result": { "protocol": 1 } })
            } else if method == "dev_verify_ui" {
                observe_count += 1;
                if observe_count == 1 {
                    json!({
                        "id": id,
                        "result": {
                            "ready": true,
                            "surface": 1,
                            "frame": 1,
                            "layer": "primary",
                            "focus": "page",
                            "state": {},
                            "nodes": [
                                { "key": "1", "id": "root", "role": "Window", "name": "App", "token": "t1", "bounds": [0, 0, 800, 600], "children": [] }
                            ]
                        }
                    })
                } else if observe_count == 2 {
                    json!({
                        "id": id,
                        "result": {
                            "ready": true,
                            "surface": 1,
                            "frame": 2,
                            "layer": "primary",
                            "focus": "search",
                            "state": {},
                            "nodes": [
                                { "key": "1", "id": "root", "role": "Window", "name": "App", "token": "t1", "bounds": [0, 0, 800, 600], "children": ["2"] },
                                { "key": "2", "id": "search", "role": "TextInput", "name": "Search", "focused": true, "token": "t2", "bounds": [10, 10, 200, 30], "children": [] }
                            ]
                        }
                    })
                } else {
                    // Simulate abrupt host disconnect before replying.
                    drop(writer1);
                    drop(reader1);
                    break;
                }
            } else {
                panic!("unexpected method on conn 1: {method}");
            };
            writeln!(writer1, "{reply}").expect("write reply 1");
            writer1.flush().expect("flush reply 1");
        }

        // Connection 2: TextInput is now gone.
        let (stream2, _) = listener.accept().expect("accept conn 2");
        let mut reader2 = BufReader::new(stream2.try_clone().expect("clone conn 2"));
        let mut writer2 = stream2;
        loop {
            line.clear();
            let n = reader2.read_line(&mut line).expect("read conn 2");
            if n == 0 {
                break;
            }
            let req: Value = serde_json::from_str(line.trim()).expect("parse req 2");
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let reply = if method == "hello" {
                json!({ "id": id, "result": { "protocol": 1 } })
            } else if method == "dev_verify_ui" {
                json!({
                    "id": id,
                    "result": {
                        "ready": true,
                        "surface": 2,
                        "frame": 1,
                        "layer": "primary",
                        "focus": "page",
                        "state": {},
                        "nodes": [
                            { "key": "1", "id": "root", "role": "Window", "name": "App", "token": "t3", "bounds": [0, 0, 800, 600], "children": [] }
                        ]
                    }
                })
            } else {
                panic!("unexpected method on conn 2: {method}");
            };
            writeln!(writer2, "{reply}").expect("write reply 2");
            writer2.flush().expect("flush reply 2");
        }
    });

    let mut lazy = LazySession::new(socket, "dev_verify_ui", out_dir);

    // 1. Wait for TextInput to become focused (succeeds on frame 2).
    let resp1 = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "ui_wait_for",
                "arguments": {
                    "target": { "id": "search", "role": "TextInput" },
                    "state": "focused",
                    "timeout": 2.0
                }
            }
        }),
        &mut lazy,
    )
    .expect("reply 1");
    assert_eq!(resp1["result"]["isError"], false, "resp1: {resp1}");
    let body1: Value =
        serde_json::from_str(resp1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body1["ok"], true);
    assert_eq!(body1["waited"]["state"], "focused");
    assert_eq!(body1["matches"].as_array().unwrap().len(), 1);
    assert_eq!(body1["matches"][0]["id"], "search");

    // 2. Server closes connection 1; call returns isError: true cleanly.
    let resp2 = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "ui_snapshot", "arguments": {} }
        }),
        &mut lazy,
    )
    .expect("reply 2");
    assert_eq!(resp2["result"]["isError"], true, "resp2: {resp2}");
    let body2: Value =
        serde_json::from_str(resp2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body2["ok"], false);
    assert!(
        body2["error"]
            .as_str()
            .unwrap_or("")
            .contains("socket closed unexpectedly"),
        "body2: {body2}"
    );

    // 3. Subsequent ui_wait_for reconnects on connection 2 and succeeds.
    let resp3 = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "ui_wait_for",
                "arguments": {
                    "target": { "id": "search", "role": "TextInput" },
                    "state": "hidden",
                    "timeout": 2.0
                }
            }
        }),
        &mut lazy,
    )
    .expect("reply 3");
    assert_eq!(resp3["result"]["isError"], false, "resp3: {resp3}");
    let body3: Value =
        serde_json::from_str(resp3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body3["ok"], true);
    assert_eq!(body3["waited"]["state"], "hidden");
    assert_eq!(body3["matches"], json!([]));

    drop(lazy);
    server.join().expect("server thread finished");
}
