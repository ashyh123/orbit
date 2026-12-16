#![cfg(unix)]

use gpui_pilot::client::{LazySession, Session, SocketClient};
use gpui_pilot::mcp::{handle_message_lazy, MCP_PROTOCOL_VERSION};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
    assert_eq!(tools.len(), 16);
    assert!(tools
        .iter()
        .any(|t| t.get("name").and_then(Value::as_str) == Some("ui_wait_for")));
    assert!(tools
        .iter()
        .any(|t| t.get("name").and_then(Value::as_str) == Some("ui_windows")));
    assert!(tools
        .iter()
        .any(|t| t.get("name").and_then(Value::as_str) == Some("ui_select_window")));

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
            .contains("disconnected: peer closed connection"),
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

#[test]
fn settle_waits_for_token_and_state_stability_with_identical_bounds() {
    let dir = TempDir::new("gp-settle");
    let socket = dir.path().join("settle.sock");
    let out_dir = dir.path().join("out");

    let listener = UnixListener::bind(&socket).expect("bind unix socket");
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut writer = stream;
        let mut observe_count = 0usize;
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).expect("read") == 0 {
                break;
            }
            let req: Value = serde_json::from_str(line.trim()).expect("parse req");
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let reply = if method == "hello" {
                json!({ "id": id, "result": { "protocol": 1 } })
            } else {
                observe_count += 1;
                // Frames 1..=3 keep identical bounds, but change token (frame 2) and state (frame 3).
                // Frame 4 matches frame 3, so settle must stop on frame 4 (not frame 2).
                let (token, title) = match observe_count {
                    1 => ("tok-a", "One"),
                    2 => ("tok-b", "One"),
                    _ => ("tok-b", "Two"),
                };
                json!({
                    "id": id,
                    "result": {
                        "ready": true,
                        "window": 1,
                        "surface": 1,
                        "frame": observe_count,
                        "layer": "browser",
                        "focus": "page",
                        "state": { "title": title },
                        "nodes": [
                            { "key": "1", "id": "root", "role": "Window", "name": "App", "token": token, "bounds": [0, 0, 800, 600], "focused": false, "children": [] }
                        ]
                    }
                })
            };
            writeln!(writer, "{reply}").expect("write reply");
            writer.flush().expect("flush reply");
        }
        observe_count
    });

    let mut lazy = LazySession::new(socket, "dev_verify_ui", out_dir);
    let resp = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "ui_snapshot", "arguments": {} }
        }),
        &mut lazy,
    )
    .expect("snapshot reply");
    assert_eq!(resp["result"]["isError"], false, "resp: {resp}");
    let body: Value =
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["state"]["title"], "Two");
    assert!(body["frame"].as_u64().unwrap() >= 4);

    drop(lazy);
    let count = server.join().expect("server thread finished");
    assert!(
        count >= 4,
        "expected settle to poll past token/state changes, got {count}"
    );
}

#[test]
fn mcp_windows_and_select_window_route_subsequent_snapshots() {
    let dir = TempDir::new("gp-win");
    let socket = dir.path().join("win.sock");
    let out_dir = dir.path().join("out");

    let listener = UnixListener::bind(&socket).expect("bind unix socket");
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut writer = stream;
        let mut seen_windows: Vec<Option<u64>> = Vec::new();
        let mut frame_seq = 0u64;
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).expect("read") == 0 {
                break;
            }
            let req: Value = serde_json::from_str(line.trim()).expect("parse req");
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let params = &req["params"];
            let reply = if method == "hello" {
                json!({ "id": id, "result": { "protocol": 1 } })
            } else if params["op"] == "list_windows" {
                json!({
                    "id": id,
                    "result": {
                        "windows": [
                            { "window": 1, "kind": "browser", "title": "Main", "focused": true, "active": true },
                            { "window": 2, "kind": "settings", "title": "Settings", "focused": false, "active": false }
                        ]
                    }
                })
            } else if params["op"] == "observe" {
                let requested = params.get("window").and_then(Value::as_u64);
                seen_windows.push(requested);
                frame_seq += 1;
                let win_id = requested.unwrap_or(1);
                let kind = if win_id == 2 { "settings" } else { "browser" };
                json!({
                    "id": id,
                    "result": {
                        "ready": true,
                        "window": win_id,
                        "surface": win_id * 10,
                        "frame": frame_seq,
                        "layer": "browser",
                        "focus": "control",
                        "state": { "window_kind": kind },
                        "nodes": [
                            { "key": "1", "id": "root", "role": "Window", "name": kind, "token": format!("t{win_id}"), "bounds": [0, 0, 800, 600], "focused": false, "children": [] }
                        ]
                    }
                })
            } else {
                panic!("unexpected params: {params}");
            };
            writeln!(writer, "{reply}").expect("write reply");
            writer.flush().expect("flush reply");
        }
        seen_windows
    });

    let mut lazy = LazySession::new(socket, "dev_verify_ui", out_dir);

    // 1. List windows.
    let list = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "ui_windows", "arguments": {} }
        }),
        &mut lazy,
    )
    .expect("windows reply");
    assert_eq!(list["result"]["isError"], false, "list: {list}");
    let list_body: Value =
        serde_json::from_str(list["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(list_body["windows"].as_array().unwrap().len(), 2);
    assert_eq!(list_body["selected_window"], Value::Null);

    // 2. Select window 2.
    let sel = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "ui_select_window", "arguments": { "window": 2 } }
        }),
        &mut lazy,
    )
    .expect("select reply");
    assert_eq!(sel["result"]["isError"], false, "sel: {sel}");
    let sel_body: Value =
        serde_json::from_str(sel["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sel_body["selected_window"], 2);
    assert_eq!(sel_body["window"], 2);
    assert_eq!(sel_body["state"]["window_kind"], "settings");

    // 3. Subsequent ui_snapshot routes to window 2.
    let snap = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "ui_snapshot", "arguments": {} }
        }),
        &mut lazy,
    )
    .expect("snap reply");
    assert_eq!(snap["result"]["isError"], false, "snap: {snap}");
    let snap_body: Value =
        serde_json::from_str(snap["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(snap_body["window"], 2);

    // 4. Switch back to default (null).
    let reset = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "ui_select_window", "arguments": { "window": null } }
        }),
        &mut lazy,
    )
    .expect("reset reply");
    assert_eq!(reset["result"]["isError"], false, "reset: {reset}");
    let reset_body: Value =
        serde_json::from_str(reset["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reset_body["selected_window"], Value::Null);
    assert_eq!(reset_body["window"], 1);

    drop(lazy);
    let seen = server.join().expect("server thread finished");
    assert!(
        seen.contains(&Some(2)),
        "expected window 2 observes, got {seen:?}"
    );
    assert!(
        seen.last() == Some(&None),
        "expected final observe without window pin, got {seen:?}"
    );
}

#[test]
fn action_closing_pinned_window_unpins_and_falls_back_to_primary() {
    let dir = TempDir::new("gp-close-pin");
    let sock_path = dir.path().join("mock.sock");
    let out_dir = dir.path().join("out");
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept client");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut writer = stream;
        let mut window_2_open = true;
        let mut frame = 10_u64;
        let mut line = String::new();
        while reader.read_line(&mut line).expect("read request") > 0 {
            let req: Value = serde_json::from_str(line.trim()).expect("parse request");
            line.clear();
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let params = &req["params"];
            let reply = if method == "hello" {
                json!({ "id": id, "result": { "protocol": 1 } })
            } else if params["op"] == "list_windows" {
                let mut windows = vec![json!({
                    "window": 1, "kind": "browser", "title": "Main", "focused": !window_2_open, "active": !window_2_open
                })];
                if window_2_open {
                    windows.push(json!({
                        "window": 2, "kind": "settings", "title": "Settings", "focused": true, "active": true
                    }));
                }
                json!({ "id": id, "result": { "windows": windows } })
            } else if params["op"] == "observe" {
                let req_win = params.get("window").and_then(Value::as_u64);
                if req_win == Some(2) && !window_2_open {
                    json!({
                        "id": id,
                        "error": { "code": "stale_ref", "message": "Requested window is no longer available. List windows again." }
                    })
                } else {
                    let active_win = req_win.unwrap_or(1);
                    let kind = if active_win == 2 {
                        "settings"
                    } else {
                        "browser"
                    };
                    json!({
                        "id": id,
                        "result": {
                            "ready": true,
                            "window": active_win,
                            "surface": active_win * 10,
                            "frame": frame,
                            "layer": "browser",
                            "focus": "control",
                            "state": { "window_kind": kind },
                            "nodes": [
                                { "key": "1", "id": "root", "role": "Window", "name": kind, "token": format!("t{active_win}"), "bounds": [0, 0, 800, 600], "focused": false, "children": [] }
                            ]
                        }
                    })
                }
            } else if params["op"] == "press" {
                window_2_open = false;
                frame += 1;
                json!({ "id": id, "result": { "dispatched": true, "frame": frame } })
            } else {
                json!({ "id": id, "error": { "code": "bad_request", "message": "unexpected op" } })
            };
            writeln!(writer, "{reply}").expect("write reply");
            writer.flush().expect("flush reply");
        }
    });

    let mut lazy = LazySession::new(sock_path, "dev_verify_ui", out_dir);
    let sel = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "ui_select_window", "arguments": { "window": 2 } }
        }),
        &mut lazy,
    )
    .expect("select reply");
    assert_eq!(sel["result"]["isError"], false, "sel: {sel}");

    let press = handle_message_lazy(
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "ui_press", "arguments": { "key": "cmd-w" } }
        }),
        &mut lazy,
    )
    .expect("press reply");
    assert_eq!(press["result"]["isError"], false, "press: {press}");
    let body: Value =
        serde_json::from_str(press["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["window_closed"], 2);
    assert_eq!(body["selected_window"], Value::Null);
    assert_eq!(body["state"]["window_kind"], "browser");

    drop(lazy);
    server.join().expect("server finished");
}

const TINY_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

#[test]
fn expect_and_wait_for_within_three_levels_before_and_after_removal() {
    let dir = TempDir::new("gp-within");
    let sock_path = dir.path().join("mock.sock");
    let out_dir = dir.path().join("out");
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
    let child_present = Arc::new(AtomicBool::new(true));
    let child_present_srv = Arc::clone(&child_present);

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut writer = stream;
        let mut line = String::new();
        let mut frame = 0u64;
        while reader.read_line(&mut line).expect("read") > 0 {
            let req: Value = serde_json::from_str(line.trim()).expect("parse");
            line.clear();
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let reply = if method == "hello" {
                json!({ "id": id, "result": { "protocol": 1 } })
            } else {
                frame += 1;
                let has_child = child_present_srv.load(Ordering::SeqCst);
                let mut nodes = vec![
                    json!({ "key": "1", "id": "grandparent", "role": "Window", "name": "GP", "token": "t1", "bounds": [0, 0, 800, 600], "children": ["2"] }),
                    json!({ "key": "2", "id": "parent", "role": "Group", "name": "P", "token": "t2", "bounds": [10, 10, 400, 300], "children": if has_child { vec!["3"] } else { vec![] } }),
                ];
                if has_child {
                    nodes.push(json!({ "key": "3", "id": "child", "role": "Button", "name": "Go", "token": "t3", "bounds": [20, 20, 80, 30], "children": [] }));
                }
                json!({
                    "id": id,
                    "result": {
                        "ready": true,
                        "surface": 1,
                        "frame": frame,
                        "layer": "primary",
                        "focus": "page",
                        "state": {},
                        "nodes": nodes
                    }
                })
            };
            writeln!(writer, "{reply}").expect("write");
            writer.flush().expect("flush");
        }
    });

    let mut client = SocketClient::connect(&sock_path, "dev_verify_ui").expect("connect");
    client.hello().expect("hello");
    let mut session = Session::new(client, out_dir).expect("session");

    let target = json!({
        "id": "child",
        "within": { "id": "parent", "within": { "id": "grandparent" } }
    });

    let exp_one = session
        .request(json!({ "op": "expect", "target": target.clone(), "count": 1, "timeout": 1.0 }));
    assert_eq!(exp_one["ok"], true, "exp_one: {exp_one}");

    let wait_vis = session.request(
        json!({ "op": "wait_for", "target": target.clone(), "state": "visible", "timeout": 1.0 }),
    );
    assert_eq!(wait_vis["ok"], true, "wait_vis: {wait_vis}");
    assert_eq!(wait_vis["matches"].as_array().unwrap().len(), 1);
    assert_eq!(wait_vis["matches"][0]["id"], "child");

    child_present.store(false, Ordering::SeqCst);

    let exp_zero = session
        .request(json!({ "op": "expect", "target": target.clone(), "count": 0, "timeout": 1.0 }));
    assert_eq!(exp_zero["ok"], true, "exp_zero: {exp_zero}");

    let wait_hid = session
        .request(json!({ "op": "wait_for", "target": target, "state": "hidden", "timeout": 1.0 }));
    assert_eq!(wait_hid["ok"], true, "wait_hid: {wait_hid}");
    assert_eq!(wait_hid["matches"].as_array().unwrap().len(), 0);

    drop(session);
    server.join().expect("server");
}

#[test]
fn mcp_reconnect_preserves_steps_report_and_screenshots_and_surfaces_save_error() {
    let dir = TempDir::new("gp-reconnect-keep");
    let sock_path = dir.path().join("mock.sock");
    let out_dir = dir.path().join("out");
    let listener = UnixListener::bind(&sock_path).expect("bind");
    let clicks = Arc::new(AtomicUsize::new(0));
    let clicks_srv = Arc::clone(&clicks);

    let server = thread::spawn(move || {
        // Conn 1: hello, screenshot, then disconnect on windows, then another conn handles action+disconnect
        let (stream1, _) = listener.accept().expect("accept 1");
        let mut r1 = BufReader::new(stream1.try_clone().expect("clone 1"));
        let mut w1 = stream1;
        let mut line = String::new();
        while r1.read_line(&mut line).expect("read 1") > 0 {
            let req: Value = serde_json::from_str(line.trim()).expect("parse 1");
            line.clear();
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let op = req["params"]["op"].as_str().unwrap_or("");
            if method == "hello" {
                writeln!(w1, "{}", json!({ "id": id, "result": { "protocol": 1 } })).unwrap();
            } else if op == "observe" {
                let mut res = json!({
                    "ready": true,
                    "surface": 1,
                    "frame": 1,
                    "layer": "primary",
                    "focus": "page",
                    "state": {},
                    "nodes": [
                        { "key": "1", "id": "btn", "role": "Button", "name": "OK", "token": "t1", "bounds": [0, 0, 40, 20], "children": [] }
                    ]
                });
                if req["params"]["capture"] == true {
                    res["png"] = json!(TINY_PNG_B64);
                }
                writeln!(w1, "{}", json!({ "id": id, "result": res })).unwrap();
            } else if op == "list_windows" {
                drop(w1);
                drop(r1);
                break;
            }
            w1.flush().unwrap();
        }

        // Conn 2: windows succeeds, screenshot succeeds, click disconnects (must not replay)
        let (stream2, _) = listener.accept().expect("accept 2");
        let mut r2 = BufReader::new(stream2.try_clone().expect("clone 2"));
        let mut w2 = stream2;
        while r2.read_line(&mut line).expect("read 2") > 0 {
            let req: Value = serde_json::from_str(line.trim()).expect("parse 2");
            line.clear();
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let op = req["params"]["op"].as_str().unwrap_or("");
            if method == "hello" {
                writeln!(w2, "{}", json!({ "id": id, "result": { "protocol": 1 } })).unwrap();
            } else if op == "list_windows" {
                writeln!(w2, "{}", json!({ "id": id, "result": { "windows": [{ "window": 1, "kind": "browser" }] } })).unwrap();
            } else if op == "observe" {
                let mut res = json!({
                    "ready": true,
                    "surface": 2,
                    "frame": 2,
                    "layer": "primary",
                    "focus": "page",
                    "state": {},
                    "nodes": [
                        { "key": "1", "id": "btn", "role": "Button", "name": "OK", "token": "t2", "bounds": [0, 0, 40, 20], "children": [] }
                    ]
                });
                if req["params"]["capture"] == true {
                    res["png"] = json!(TINY_PNG_B64);
                }
                writeln!(w2, "{}", json!({ "id": id, "result": res })).unwrap();
            } else if op == "click" {
                clicks_srv.fetch_add(1, Ordering::SeqCst);
                drop(w2);
                drop(r2);
                break;
            }
            w2.flush().unwrap();
        }
    });

    let mut lazy = LazySession::new(sock_path, "dev_verify_ui", out_dir.clone());

    let call_mcp = |lazy: &mut LazySession, id: u64, name: &str, arguments: Value| -> Value {
        let resp = handle_message_lazy(
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } }),
            lazy,
        )
        .unwrap();
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    let s1 = call_mcp(
        &mut lazy,
        1,
        "ui_note",
        json!({ "kind": "defect", "text": "keep-this-note", "priority": "P1" }),
    );
    assert_eq!(s1["ok"], true);
    assert_eq!(s1["step"], 1);

    let s2 = call_mcp(&mut lazy, 2, "ui_screenshot", json!({}));
    assert_eq!(s2["ok"], true);
    assert_eq!(s2["step"], 2);
    assert_eq!(s2["screenshot"], "002.png");

    // Step 3 disconnects on ui_windows
    let s3 = call_mcp(&mut lazy, 3, "ui_windows", json!({}));
    assert_eq!(s3["ok"], false);
    assert_eq!(s3["code"], "disconnected");
    assert_eq!(s3["step"], 3);

    // Step 4 reconnects on ui_windows
    let s4 = call_mcp(&mut lazy, 4, "ui_windows", json!({}));
    assert_eq!(s4["ok"], true);
    assert_eq!(s4["step"], 4);

    // Step 5 takes screenshot -> 005.png, does not overwrite 002.png
    let s5 = call_mcp(&mut lazy, 5, "ui_screenshot", json!({}));
    assert_eq!(s5["ok"], true);
    assert_eq!(s5["step"], 5);
    assert_eq!(s5["screenshot"], "005.png");

    // Step 6: Read-only steps.json surfaces save_error
    let steps_path = out_dir.join("steps.json");
    fs::set_permissions(&steps_path, fs::Permissions::from_mode(0o444)).unwrap();
    let s6_ro = call_mcp(
        &mut lazy,
        6,
        "ui_note",
        json!({ "kind": "task", "text": "ro-test" }),
    );
    fs::set_permissions(&steps_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(s6_ro["ok"], false, "s6_ro: {s6_ro}");
    assert!(
        s6_ro.get("save_error").and_then(Value::as_str).is_some(),
        "s6_ro: {s6_ro}"
    );

    // Step 7 click disconnects, dispatched at most once
    let s7 = call_mcp(
        &mut lazy,
        7,
        "ui_click",
        json!({ "target": { "id": "btn" } }),
    );
    assert_eq!(s7["ok"], false);
    assert_eq!(s7["code"], "disconnected");
    assert_eq!(s7["step"], 7);
    assert_eq!(clicks.load(Ordering::SeqCst), 1);

    assert!(out_dir.join("002.png").is_file());
    assert!(out_dir.join("005.png").is_file());
    let steps: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(out_dir.join("steps.json")).unwrap()).unwrap();
    let step_nums: Vec<u64> = steps.iter().map(|s| s["step"].as_u64().unwrap()).collect();
    assert_eq!(step_nums, vec![1, 2, 3, 4, 5, 6, 7]);
    let report = fs::read_to_string(out_dir.join("report.md")).unwrap();
    assert!(report.contains("keep-this-note"));
    assert!(report.contains("002.png"));
    assert!(report.contains("005.png"));

    drop(lazy);
    server.join().expect("server");
}

#[test]
fn wait_for_and_expect_reject_late_success_and_unresponsive_server_timeout() {
    let dir = TempDir::new("gp-timeout");
    let sock_path = dir.path().join("mock.sock");
    let out_dir = dir.path().join("out");
    let listener = UnixListener::bind(&sock_path).expect("bind");
    let mode = Arc::new(AtomicUsize::new(0)); // 0 = delay 200ms, 1 = immediate match, 2 = hang
    let mode_srv = Arc::clone(&mode);

    let server = thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            let mode_conn = Arc::clone(&mode_srv);
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut writer = stream;
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line) {
                    if n == 0 {
                        break;
                    }
                    let req: Value = serde_json::from_str(line.trim()).expect("parse");
                    line.clear();
                    let id = req["id"].clone();
                    let method = req["method"].as_str().unwrap_or("");
                    if method == "hello" {
                        let _ = writeln!(
                            writer,
                            "{}",
                            json!({ "id": id, "result": { "protocol": 1 } })
                        );
                        let _ = writer.flush();
                        continue;
                    }
                    let cur_mode = mode_conn.load(Ordering::SeqCst);
                    if cur_mode == 0 {
                        thread::sleep(Duration::from_millis(200));
                    } else if cur_mode == 2 {
                        thread::sleep(Duration::from_secs(5));
                        break;
                    }
                    let _ = writeln!(
                        writer,
                        "{}",
                        json!({
                            "id": id,
                            "result": {
                                "ready": true,
                                "surface": 1,
                                "frame": 1,
                                "layer": "primary",
                                "focus": "page",
                                "state": { "done": true },
                                "nodes": [
                                    { "key": "1", "id": "target", "role": "Button", "name": "Ready", "token": "t1", "bounds": [0, 0, 50, 20], "children": [] }
                                ]
                            }
                        })
                    );
                    let _ = writer.flush();
                }
            });
        }
    });

    let mut lazy = LazySession::new(sock_path, "dev_verify_ui", out_dir);

    // 1. Late success (200ms > 30ms timeout) must fail with timeout
    let late_wait = lazy.request(json!({
        "op": "wait_for",
        "target": { "id": "target" },
        "timeout": 0.03
    }));
    assert_eq!(late_wait["ok"], false, "late_wait: {late_wait}");
    assert!(late_wait["error"]
        .as_str()
        .unwrap_or("")
        .contains("timed out"));

    let late_exp = lazy.request(json!({
        "op": "expect",
        "state": { "done": true },
        "timeout": 0.03
    }));
    assert_eq!(late_exp["ok"], false, "late_exp: {late_exp}");
    assert!(late_exp["error"]
        .as_str()
        .unwrap_or("")
        .contains("timed out"));

    // 2. On-time match succeeds
    mode.store(1, Ordering::SeqCst);
    let ok_wait = lazy.request(json!({
        "op": "wait_for",
        "target": { "id": "target" },
        "timeout": 1.0
    }));
    assert_eq!(ok_wait["ok"], true, "ok_wait: {ok_wait}");

    // 3. Unresponsive server times out near deadline (well under 1s, not 30s)
    mode.store(2, Ordering::SeqCst);
    let start = Instant::now();
    let hang_exp = lazy.request(json!({
        "op": "expect",
        "state": { "done": true },
        "timeout": 0.05
    }));
    let elapsed = start.elapsed();
    assert_eq!(hang_exp["ok"], false, "hang_exp: {hang_exp}");
    assert!(hang_exp["error"]
        .as_str()
        .unwrap_or("")
        .contains("timed out"));
    assert!(
        elapsed < Duration::from_millis(500),
        "took too long: {elapsed:?}"
    );

    drop(lazy);
    drop(server);
}

#[test]
fn disconnected_code_preserved_across_connect_hello_and_mid_call() {
    let dir = TempDir::new("gp-disc-code");
    let missing_sock = dir.path().join("missing.sock");
    let out_dir = dir.path().join("out");

    // 1. Connect failure via LazySession & MCP
    let mut lazy_missing = LazySession::new(missing_sock, "dev_verify_ui", out_dir.clone());
    let mcp_missing = handle_message_lazy(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "ui_snapshot", "arguments": {} } }),
        &mut lazy_missing,
    )
    .unwrap();
    let parsed_missing: Value = serde_json::from_str(
        mcp_missing["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(parsed_missing["ok"], false);
    assert_eq!(parsed_missing["code"], "disconnected");

    // 2. Handshake (hello) failure & 3. Mid-request disconnect
    let sock_path = dir.path().join("mock.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind");
    let action_count = Arc::new(AtomicUsize::new(0));
    let action_count_srv = Arc::clone(&action_count);

    let server = thread::spawn(move || {
        // Conn 1: close immediately during hello
        let (s1, _) = listener.accept().expect("accept 1");
        drop(s1);

        // Conn 2: hello + observe succeed, then click closes mid-call
        let (s2, _) = listener.accept().expect("accept 2");
        let mut r2 = BufReader::new(s2.try_clone().expect("clone 2"));
        let mut w2 = s2;
        let mut line = String::new();
        while r2.read_line(&mut line).expect("read 2") > 0 {
            let req: Value = serde_json::from_str(line.trim()).expect("parse 2");
            line.clear();
            let id = req["id"].clone();
            let method = req["method"].as_str().unwrap_or("");
            let op = req["params"]["op"].as_str().unwrap_or("");
            if method == "hello" {
                writeln!(w2, "{}", json!({ "id": id, "result": { "protocol": 1 } })).unwrap();
            } else if op == "observe" {
                writeln!(
                    w2,
                    "{}",
                    json!({
                        "id": id,
                        "result": {
                            "ready": true, "surface": 1, "frame": 1, "layer": "primary", "focus": "page", "state": {},
                            "nodes": [{ "key": "1", "id": "btn", "role": "Button", "name": "Go", "token": "t1", "bounds": [0, 0, 20, 20], "children": [] }]
                        }
                    })
                )
                .unwrap();
            } else if op == "click" {
                action_count_srv.fetch_add(1, Ordering::SeqCst);
                drop(w2);
                drop(r2);
                break;
            }
            w2.flush().unwrap();
        }
    });

    let mut lazy = LazySession::new(sock_path, "dev_verify_ui", out_dir);

    // Hello failure
    let hello_fail = handle_message_lazy(
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "ui_windows", "arguments": {} } }),
        &mut lazy,
    )
    .unwrap();
    let parsed_hello: Value =
        serde_json::from_str(hello_fail["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed_hello["ok"], false);
    assert_eq!(parsed_hello["code"], "disconnected");

    // Reconnect & observe
    let snap = lazy.request(json!({ "op": "snapshot" }));
    assert_eq!(snap["ok"], true);

    // Mid-request disconnect on click (must not replay)
    let mid_fail = handle_message_lazy(
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "ui_click", "arguments": { "target": { "id": "btn" } } } }),
        &mut lazy,
    )
    .unwrap();
    let parsed_mid: Value =
        serde_json::from_str(mid_fail["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed_mid["ok"], false);
    assert_eq!(parsed_mid["code"], "disconnected");
    assert_eq!(action_count.load(Ordering::SeqCst), 1);

    drop(lazy);
    server.join().expect("server");
}
