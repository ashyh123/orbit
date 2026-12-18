#![cfg(unix)]

//! BUG-103: fake a host that misses deadlines and sends plausible but unrelated replies.

use gpui_pilot::client::{LazySession, SocketClient};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LIMIT: Duration = Duration::from_secs(5);

struct Host {
    dir: PathBuf,
    path: PathBuf,
    listener: UnixListener,
}

fn fresh_dir() -> PathBuf {
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = fs::canonicalize("/tmp")
        .unwrap()
        .join(format!("pilot-{}-{nonce}-{seq}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    dir
}

impl Host {
    fn new_in(dir: PathBuf) -> Self {
        let path = dir.join("ui.sock");
        assert!(path.as_os_str().len() <= 103);
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self {
            dir,
            path,
            listener,
        }
    }

    fn new() -> Self {
        Self::new_in(fresh_dir())
    }

    fn accept(&self) -> Peer {
        let deadline = Instant::now() + LIMIT;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(LIMIT)).unwrap();
                    stream.set_write_timeout(Some(LIMIT)).unwrap();
                    return Peer(BufReader::new(stream));
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::park_timeout(Duration::from_millis(5));
                }
                Err(e) => panic!("Expected a new connection: {e}"),
            }
        }
    }

    fn handshake(&self) -> Peer {
        let mut peer = self.accept();
        let hello = peer.next("hello");
        assert_eq!(hello["params"]["protocol"], 1);
        peer.reply(&hello, json!({"protocol":1, "channel":"cli"}));
        peer
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Peer(BufReader<UnixStream>);

impl Peer {
    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("expected a request")
    }

    fn next(&mut self, op: &str) -> Value {
        let request = self.read();
        if op == "hello" {
            assert_eq!(request["method"], "hello");
        } else {
            assert_eq!(request["method"], "test_ui");
            assert_eq!(request["params"]["op"], op);
        }
        request
    }

    fn reply(&mut self, request: &Value, result: Value) {
        writeln!(
            self.0.get_mut(),
            "{}",
            json!({"id":request["id"],"result":result})
        )
        .unwrap();
    }

    fn list(&mut self) {
        let request = self.next("list_windows");
        self.reply(
            &request,
            json!({"windows":[{"window":2,"kind":"settings"}]}),
        );
    }

    fn closed(&mut self) {
        let mut line = String::new();
        assert_eq!(
            self.0.read_line(&mut line).unwrap(),
            0,
            "unexpected replay or evidence: {line}"
        );
    }
}

fn frame() -> Value {
    json!({
        "ready":true,"window":2,"surface":3,"frame":4,"layer":"browser","focus":"page","state":{},
        "nodes":[{"key":"private-key","token":"private-token","focus_key":"private-focus",
                  "role":"Window","name":"App","id":"root","children":[],"bounds":[0,0,800,600]}]
    })
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn timeout_then_windows(mcp: bool, partial: bool) {
    let host = Host::new();
    let out = host.dir.join("out");
    let mut command = Command::new(env!("CARGO_BIN_EXE_gpui-pilot"));
    if mcp {
        command.arg("--mcp");
    }
    let mut process = Process(
        command
            .env("HOME", &host.dir)
            .arg("--socket")
            .arg(&host.path)
            .args(["--method", "test_ui"])
            .arg("--out")
            .arg(&out)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = process.0.stdin.take().unwrap();
    for (step, mut cmd) in [
        json!({"op":"windows"}),
        if mcp {
            json!({"op":"wait_for","target":{"role":"Window"},"timeout":0.1})
        } else {
            json!({"op":"expect","state":{"tab_count":3},"timeout":0.1})
        },
        json!({"op":"windows"}),
        json!({"op":"snapshot"}),
        json!({"op":"press","key":"cmd-shift-t"}),
        json!({"op":"windows"}),
    ]
    .into_iter()
    .enumerate()
    {
        if mcp {
            let op = cmd.as_object_mut().unwrap().remove("op").unwrap();
            cmd = json!({"jsonrpc":"2.0","id":step+1,"method":"tools/call",
                "params":{"name":format!("ui_{}",op.as_str().unwrap()),"arguments":cmd}});
        }
        writeln!(stdin, "{cmd}").unwrap();
    }
    drop(stdin);

    let mut first = host.handshake();
    first.list();
    let delayed = first.next("observe");
    let mut stale = frame();
    stale["png"] = json!("private-png");
    let late = format!("{}\n", json!({"id":delayed["id"],"result":stale}));
    let split = if partial { late.len() / 2 } else { 0 };
    first
        .0
        .get_mut()
        .write_all(&late.as_bytes()[..split])
        .unwrap();
    // Wait for the deadline through EOF, never by racing a fixed sleep.
    first.closed();
    let _ = first.0.get_mut().write_all(&late.as_bytes()[split..]);

    let mut second = host.handshake();
    second.list();
    loop {
        let request = second.read();
        if request["params"]["op"] == "press" {
            assert_eq!(request["params"]["guard"]["token"], "private-token");
            // An ACK with a different ID cannot prove this dispatch.
            let wrong = json!({"id":0,"result":{"dispatched":true,"frame":4}});
            writeln!(second.0.get_mut(), "{wrong}").unwrap();
            break;
        }
        assert_eq!(request["params"]["op"], "observe");
        second.reply(&request, frame());
    }
    second.closed();
    let mut third = host.handshake();
    third.list();
    third.closed();

    let stdout = BufReader::new(process.0.stdout.take().unwrap());
    let replies: Vec<Value> = stdout
        .lines()
        .take(6)
        .map(|line| {
            let text = line.unwrap();
            assert!(!text.contains("private-"), "{text}");
            let reply: Value = serde_json::from_str(&text).unwrap();
            if mcp {
                serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap()
            } else {
                reply
            }
        })
        .collect();
    assert!(process.0.wait().unwrap().success());
    assert_eq!(replies.len(), 6);
    for (i, reply) in replies.iter().enumerate() {
        assert_eq!(reply["step"], i + 1);
        match i + 1 {
            2 | 5 => {
                assert_eq!(reply["ok"], false);
                assert_eq!(reply["code"], "disconnected");
                assert!(reply.get("screenshot").is_none());
            }
            4 => assert_eq!(reply["ok"], true),
            _ => {
                assert_eq!(reply["ok"], true);
                assert_eq!(reply["windows"][0]["window"], 2);
                assert!(reply.get("nodes").is_none());
            }
        }
    }
    let trace = fs::read_to_string(out.join("steps.json")).unwrap();
    assert!(!trace.contains("private-"));
    let steps: Vec<Value> = serde_json::from_str(&trace).unwrap();
    assert_eq!(steps.len(), 6);
    assert!(steps[4].get("after").is_none());
    assert_eq!(steps[4]["outcome"], "unknown");
}

#[test]
fn shell_reconnects_after_a_late_line_and_never_replays_a_press() {
    timeout_then_windows(false, false);
}

#[test]
fn mcp_reconnects_after_a_partial_line_and_never_replays_a_press() {
    timeout_then_windows(true, true);
}

#[test]
fn wrong_shape_invalidates_pinned_window_and_refs_until_explicit_reselection() {
    let host = Host::new();
    let mut session = LazySession::new(host.path.clone(), "test_ui", host.dir.join("out"));
    let server = thread::spawn(move || {
        let mut first = host.handshake();
        first.list();
        let observe = first.next("observe");
        assert_eq!(observe["params"]["window"], 2);
        first.reply(&observe, frame());
        let wrong = first.next("list_windows");
        first.reply(&wrong, frame());
        first.closed();

        let mut second = host.handshake();
        second.list();
        second.list();
        let observe = second.next("observe");
        assert_eq!(observe["params"]["window"], 2);
        second.reply(&observe, frame());
        second.closed();
    });

    let select = json!({"op":"select_window","window":2});
    let initial = session.request(select.clone());
    assert_eq!(initial["ok"], true);
    let old = &initial["nodes"][0]["ref"];
    let bad = session.request(json!({"op":"windows"}));
    assert_eq!(bad["code"], "disconnected");
    assert!(!bad.to_string().contains("private-"));
    let listing = session.request(json!({"op":"windows"}));
    assert_eq!(listing["selection_required"], true);
    assert_eq!(listing["selected_window"], Value::Null);
    assert_eq!(
        session.request(json!({"op":"snapshot"}))["code"],
        "stale_ref"
    );
    assert_eq!(
        session.request(json!({"op":"select_window"}))["code"],
        "bad_request"
    );
    let new = session.request(select);
    assert_eq!(new["ok"], true);
    assert_ne!(old, &new["nodes"][0]["ref"]);
    assert_eq!(
        session.request(json!({"op":"find","target":old}))["code"],
        "stale_ref"
    );
    drop(session);
    server.join().unwrap();
}

#[test]
fn unterminated_handshake_and_wrong_protocol_permanently_close_the_stream() {
    for reply in [
        r#"{"id":1,"result":{"protocol":1}}"#,
        "{\"id\":1,\"result\":{\"protocol\":2}}\n",
    ] {
        let host = Host::new();
        let mut client = SocketClient::connect(&host.path, "test_ui").unwrap();
        let server = thread::spawn(move || {
            let mut peer = host.accept();
            peer.next("hello");
            peer.0.get_mut().write_all(reply.as_bytes()).unwrap();
            peer.0
                .get_ref()
                .shutdown(std::net::Shutdown::Write)
                .unwrap();
            peer.closed();
        });
        assert_eq!(client.hello().unwrap_err().code, "disconnected");
        assert_eq!(client.hello().unwrap_err().code, "disconnected");
        server.join().unwrap();
    }
}

// Run the compiled shell against a delayed state transition. A press is
// acknowledged immediately, but its effect appears only on observation five.
fn batch(lines: &[&str], success: bool, presses: u64) -> Vec<Value> {
    let host = Host::new();
    let out = host.dir.join("out");
    let mut process = Process(
        Command::new(env!("CARGO_BIN_EXE_gpui-pilot"))
            .env("HOME", &host.dir)
            .arg("--socket")
            .arg(&host.path)
            .args(["--method", "test_ui", "--batch"])
            .arg("--out")
            .arg(&out)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = process.0.stdin.take().unwrap();
    writeln!(stdin, "{}", lines.join("\n")).unwrap();
    drop(stdin);
    let mut peer = host.handshake();
    let (mut tick, mut acted, mut count) = (0_u64, None, 0_u64);
    loop {
        let mut line = String::new();
        if peer.0.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let req: Value = serde_json::from_str(&line).unwrap();
        let params = &req["params"];
        match params["op"].as_str().unwrap() {
            "observe" => {
                tick += 1;
                let mut view = frame();
                view["frame"] = json!(tick);
                view["state"]["done"] = json!(acted.is_some_and(|at: u64| tick >= at + 5));
                if params["capture"] == true {
                    view["png"] = json!("iVBORw0KGgo=");
                }
                peer.reply(&req, view);
            }
            "press" => {
                assert!(params.get("expect").is_none());
                assert_eq!(params["guard"]["token"], "private-token");
                acted = Some(tick);
                count += 1;
                peer.reply(&req, json!({"dispatched":true,"frame":tick}));
            }
            _ => panic!("Unexpected dispatch {params}"),
        }
    }
    let replies: Vec<Value> = BufReader::new(process.0.stdout.take().unwrap())
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert_eq!(process.0.wait().unwrap().success(), success, "{replies:?}");
    assert_eq!(count, presses);
    assert!(replies.last().unwrap().get("report").is_some());
    replies
}

#[test]
fn postconditions_retry_observations_only_and_report_actual_outcome() {
    let snap = r#"{"op":"snapshot"}"#;
    let submit = r#"{"op":"press","key":"enter","expect":{"state":{"done":true}}}"#;
    let ok = batch(&[snap, submit], true, 1);
    assert_eq!(ok[1]["outcome"], "verified");
    assert_eq!(ok[1]["diff"]["state"]["done"], json!([false, true]));
    let wrong = r#"{"op":"press","key":"enter","expect":{"layer":"missing","timeout":0.15}}"#;
    let failed = batch(&[snap, wrong, submit], false, 1);
    assert_eq!(failed[1]["outcome"], "dispatched");
    assert_eq!(failed[1]["ok"], false);
    assert!(failed[1]["screenshot"].is_string());
    assert_eq!(failed.len(), 3);
    for invalid in [
        r#"{"op":"press","key":"enter","expect":{"target":{"focused":"true"},"count":0}}"#,
        r#"{"op":"press","key":"enter","expect":{"target":{"within":"stale"},"count":0}}"#,
        r#"{"op":"press","key":"enter","expect":{"timeout":1}}"#,
    ] {
        let failed = batch(&[snap, invalid, submit], false, 0);
        assert_eq!(failed[1]["outcome"], "not_sent");
        assert_eq!(failed[1]["code"], "bad_request");
    }
}

#[test]
fn batch_requires_a_successful_check_after_final_input_and_stops_on_parse_errors() {
    let snap = r#"{"op":"snapshot"}"#;
    let press = r#"{"op":"press","key":"enter"}"#;
    let check = r#"{"op":"expect","layer":"browser"}"#;
    batch(&[], false, 0);
    batch(&[snap], false, 0);
    batch(&[snap, check, press], false, 1);
    batch(&[snap, press, check], true, 1);
    batch(&[snap, check, "invalid", press], false, 0);
}

#[test]
fn watch_skips_token_noise_and_rejects_stale_cursors() {
    let host = Host::new();
    let mut session = LazySession::new(host.path.clone(), "test_ui", host.dir.join("out"));
    let server = thread::spawn(move || {
        let mut peer = host.handshake();
        let mut tick = 0;
        loop {
            let mut line = String::new();
            if peer.0.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["params"]["op"], "observe");
            tick += 1;
            let mut view = frame();
            view["frame"] = json!(tick);
            if tick > 3 {
                view["nodes"][0]["token"] = json!("private-new");
            }
            if tick > 4 {
                view["state"]["loaded"] = json!(true);
            }
            peer.reply(&req, view);
        }
    });
    let initial = session.request(json!({"op":"snapshot"}));
    let since = initial["revision"].clone();
    let next = session.request(json!({"op":"snapshot","since":since,"timeout":1}));
    assert_eq!(next["changed"], true);
    assert_eq!(next["diff"]["state"]["loaded"], json!([null, true]));
    assert_eq!(next["diff"]["changed"], json!([]));
    assert!(!next.to_string().contains("private-"));
    let bad = session.request(json!({"op":"snapshot","since":since}));
    assert_eq!(bad["code"], "stale_ref");
    let idle = session.request(json!({"op":"snapshot","since":next["revision"],"timeout":0.2}));
    assert_eq!(idle["changed"], false);
    drop(session);
    server.join().unwrap();
}

#[test]
fn multi_chunk_json_reply_reassembles_cleanly() {
    let host = Host::new();
    let mut client = SocketClient::connect(&host.path, "test_ui").unwrap();
    let server = thread::spawn(move || {
        let mut peer = host.handshake();
        let req = peer.next("list_windows");
        let payload = format!(
            "{}\n",
            json!({"id": req["id"], "result": {"windows": [{"window": 2, "kind": "settings"}]}})
        );
        let bytes = payload.as_bytes();
        let split1 = bytes.len() / 3;
        let split2 = (bytes.len() * 2) / 3;
        for chunk in [&bytes[..split1], &bytes[split1..split2], &bytes[split2..]] {
            peer.0.get_mut().write_all(chunk).unwrap();
            peer.0.get_mut().flush().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        peer.list();
        peer.closed();
    });

    client.hello().unwrap();
    let first = client.call_ui(json!({"op":"list_windows"})).unwrap();
    assert_eq!(first["windows"][0]["window"], 2);
    let second = client.call_ui(json!({"op":"list_windows"})).unwrap();
    assert_eq!(second["windows"][0]["window"], 2);
    drop(client);
    server.join().unwrap();
}

#[test]
fn trailing_bytes_after_newline_are_rejected_and_poison_connection() {
    let host = Host::new();
    let mut client = SocketClient::connect(&host.path, "test_ui").unwrap();
    let server = thread::spawn(move || {
        let mut peer = host.handshake();
        let req = peer.next("list_windows");
        let payload = format!(
            "{}\ntrailing",
            json!({"id": req["id"], "result": {"windows": []}})
        );
        peer.0.get_mut().write_all(payload.as_bytes()).unwrap();
        peer.0.get_mut().flush().unwrap();
        peer.closed();
    });

    client.hello().unwrap();
    let err = client.call_ui(json!({"op":"list_windows"})).unwrap_err();
    assert_eq!(err.code, "disconnected");
    assert!(err.message.contains("Unexpected data after reply"));
    let poisoned = client.call_ui(json!({"op":"list_windows"})).unwrap_err();
    assert_eq!(poisoned.code, "disconnected");
    drop(client);
    server.join().unwrap();
}

#[test]
fn lazy_session_recovers_after_temporary_enoent_when_server_starts() {
    let dir = fresh_dir();
    let path = dir.join("ui.sock");
    let out = dir.join("out");
    let mut session = LazySession::new(path, "test_ui", out);

    let failed = session.request(json!({"op":"windows"}));
    assert_eq!(failed["ok"], false);
    assert_eq!(failed["code"], "disconnected");

    let host = Host::new_in(dir);
    let server = thread::spawn(move || {
        let mut peer = host.handshake();
        peer.list();
        peer.closed();
    });

    let ok = session.request(json!({"op":"windows"}));
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["windows"][0]["window"], 2);
    drop(session);
    server.join().unwrap();
}

#[test]
fn batch_stops_on_mid_batch_disconnected_and_stale_ref_and_allows_wait_for_final_assertion() {
    let snap = r#"{"op":"snapshot"}"#;
    let press = r#"{"op":"press","key":"enter"}"#;

    // Succeeds when wait_for is the final assertion.
    let wait_ok = batch(
        &[
            snap,
            press,
            r#"{"op":"wait_for","target":{"role":"Window"},"state":"visible"}"#,
        ],
        true,
        1,
    );
    assert_eq!(wait_ok[2]["ok"], true);

    // Stops mid-batch on stale_ref without running subsequent press.
    let stale_replies = batch(
        &[snap, r#"{"op":"click","target":"u_stale"}"#, press],
        false,
        0,
    );
    assert_eq!(stale_replies.len(), 3);
    assert_eq!(stale_replies[1]["ok"], false);
    assert_eq!(stale_replies[1]["code"], "stale_ref");

    // Stops mid-batch on disconnected without running subsequent press.
    let host = Host::new();
    let out = host.dir.join("out");
    let mut process = Process(
        Command::new(env!("CARGO_BIN_EXE_gpui-pilot"))
            .env("HOME", &host.dir)
            .arg("--socket")
            .arg(&host.path)
            .args(["--method", "test_ui", "--batch"])
            .arg("--out")
            .arg(&out)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = process.0.stdin.take().unwrap();
    writeln!(stdin, "{snap}\n{press}\n{press}").unwrap();
    drop(stdin);

    let mut peer = host.handshake();
    loop {
        let mut line = String::new();
        if peer.0.read_line(&mut line).unwrap() == 0 {
            break;
        }
        let req: Value = serde_json::from_str(&line).unwrap();
        match req["params"]["op"].as_str().unwrap() {
            "observe" => peer.reply(&req, frame()),
            "press" => {
                // Drop the connection mid-batch to trigger disconnected.
                drop(peer);
                break;
            }
            other => panic!("unexpected op {other}"),
        }
    }

    let replies: Vec<Value> = BufReader::new(process.0.stdout.take().unwrap())
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert!(!process.0.wait().unwrap().success());
    assert_eq!(replies.len(), 3, "{replies:?}");
    assert_eq!(replies[0]["ok"], true);
    assert_eq!(replies[1]["ok"], false);
    assert_eq!(replies[1]["code"], "disconnected");
    assert!(replies[2].get("report").is_some());
}

#[test]
fn snapshot_since_preserves_baseline_on_ready_false_timeout_and_select_window_invalidates_it() {
    use std::sync::{atomic::AtomicU8, Arc};

    let host = Host::new();
    let mut session = LazySession::new(host.path.clone(), "test_ui", host.dir.join("out"));
    let phase = Arc::new(AtomicU8::new(0));
    let server_phase = Arc::clone(&phase);

    let server = thread::spawn(move || {
        let mut peer = host.handshake();
        let mut tick = 0_u64;
        loop {
            let mut line = String::new();
            if peer.0.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            match req["params"]["op"].as_str().unwrap() {
                "list_windows" => {
                    peer.reply(&req, json!({"windows":[{"window":2,"kind":"settings"}]}));
                }
                "observe" => {
                    tick += 1;
                    match server_phase.load(Ordering::Acquire) {
                        0 => {
                            let mut view = frame();
                            view["frame"] = json!(tick);
                            peer.reply(&req, view);
                        }
                        1 => {
                            let mut view = frame();
                            view["frame"] = json!(tick);
                            server_phase.store(2, Ordering::Release);
                            peer.reply(&req, view);
                        }
                        2 => {
                            peer.reply(&req, json!({"ready": false}));
                        }
                        3 => {
                            let mut view = frame();
                            view["frame"] = json!(tick);
                            view["state"]["loaded"] = json!(true);
                            peer.reply(&req, view);
                        }
                        _ => {
                            let mut view = frame();
                            view["frame"] = json!(tick);
                            peer.reply(&req, view);
                        }
                    }
                }
                other => panic!("unexpected op {other}"),
            }
        }
    });

    let initial = session.request(json!({"op":"snapshot"}));
    assert_eq!(initial["ok"], true);
    let since = initial["revision"].clone();

    phase.store(1, Ordering::Release);
    let timed_out = session.request(json!({"op":"snapshot","since":since,"timeout":0.15}));
    assert_eq!(timed_out["ok"], false);
    assert_eq!(timed_out["code"], "failed");

    phase.store(3, Ordering::Release);
    let recovered = session.request(json!({"op":"snapshot","since":since,"timeout":0.5}));
    assert_eq!(recovered["ok"], true);
    assert_eq!(recovered["changed"], true);
    assert_eq!(recovered["diff"]["state"]["loaded"], json!([null, true]));

    phase.store(4, Ordering::Release);
    let selected_since = recovered["revision"].clone();
    let selected = session.request(json!({"op":"select_window","window":2}));
    assert_eq!(selected["ok"], true);

    let invalidated = session.request(json!({"op":"snapshot","since":selected_since}));
    assert_eq!(invalidated["ok"], false);
    assert_eq!(invalidated["code"], "stale_ref");

    drop(session);
    server.join().unwrap();
}

fn spawn_external_close_server(
    host: Host,
    window_2_open: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> thread::JoinHandle<()> {
    use std::sync::atomic::Ordering as AtomicOrdering;

    thread::spawn(move || {
        let mut peer = host.handshake();
        let mut tick = 0_u64;
        loop {
            let mut line = String::new();
            if peer.0.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            match req["params"]["op"].as_str().unwrap() {
                "list_windows" => {
                    let windows = if window_2_open.load(AtomicOrdering::Acquire) {
                        json!([{"window": 1, "kind": "browser"}, {"window": 2, "kind": "settings"}])
                    } else {
                        json!([{"window": 1, "kind": "browser"}])
                    };
                    peer.reply(&req, json!({ "windows": windows }));
                }
                "observe" => {
                    tick += 1;
                    let target_win = req["params"].get("window").and_then(Value::as_u64);
                    if target_win == Some(2) && !window_2_open.load(AtomicOrdering::Acquire) {
                        writeln!(
                            peer.0.get_mut(),
                            "{}",
                            json!({"id": req["id"], "error": {"code": "stale_ref", "message": "Window 2 not found"}})
                        )
                        .unwrap();
                    } else {
                        let mut view = frame();
                        view["window"] = json!(target_win.unwrap_or(1));
                        view["frame"] = json!(tick);
                        peer.reply(&req, view);
                    }
                }
                other => panic!("unexpected op {other}"),
            }
        }
    })
}

#[test]
fn external_pinned_window_close_requires_explicit_reselection_via_windows() {
    use std::sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc,
    };

    let host = Host::new();
    let mut session = LazySession::new(host.path.clone(), "test_ui", host.dir.join("out"));
    let window_2_open = Arc::new(AtomicBool::new(true));
    let server = spawn_external_close_server(host, Arc::clone(&window_2_open));

    let selected = session.request(json!({"op":"select_window","window":2}));
    assert_eq!(selected["ok"], true);
    assert_eq!(selected["selected_window"], 2);

    // Pinned window disappears externally while the socket stays connected.
    window_2_open.store(false, AtomicOrdering::Release);

    let listing = session.request(json!({"op":"windows"}));
    assert_eq!(listing["ok"], true);
    assert_eq!(listing["selected_window"], Value::Null);
    assert_eq!(listing["selection_required"], true);

    let blocked = session.request(json!({"op":"snapshot"}));
    assert_eq!(blocked["ok"], false);
    assert_eq!(blocked["code"], "stale_ref");

    let reselected = session.request(json!({"op":"select_window","window":null}));
    assert_eq!(reselected["ok"], true);
    assert_eq!(reselected["selected_window"], Value::Null);
    assert_eq!(reselected["window"], 1);

    let recovered = session.request(json!({"op":"snapshot"}));
    assert_eq!(recovered["ok"], true);
    assert_eq!(recovered["window"], 1);

    drop(session);
    server.join().unwrap();
}

#[test]
fn observe_externally_closed_pinned_window_sets_selection_required() {
    use std::sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc,
    };

    let host = Host::new();
    let mut session = LazySession::new(host.path.clone(), "test_ui", host.dir.join("out"));
    let window_2_open = Arc::new(AtomicBool::new(true));
    let server = spawn_external_close_server(host, Arc::clone(&window_2_open));

    let selected = session.request(json!({"op":"select_window","window":2}));
    assert_eq!(selected["ok"], true);
    assert_eq!(selected["selected_window"], 2);

    // Pinned window disappears externally; next operation is snapshot (observe) before windows().
    window_2_open.store(false, AtomicOrdering::Release);

    let snap_err = session.request(json!({"op":"snapshot"}));
    assert_eq!(snap_err["ok"], false);
    assert_eq!(snap_err["code"], "stale_ref");

    let listing = session.request(json!({"op":"windows"}));
    assert_eq!(listing["ok"], true);
    assert_eq!(listing["selected_window"], Value::Null);
    assert_eq!(listing["selection_required"], true);

    let still_blocked = session.request(json!({"op":"snapshot"}));
    assert_eq!(still_blocked["ok"], false);
    assert_eq!(still_blocked["code"], "stale_ref");

    let reselected = session.request(json!({"op":"select_window","window":1}));
    assert_eq!(reselected["ok"], true);
    assert_eq!(reselected["selected_window"], 1);
    assert_eq!(reselected["window"], 1);

    drop(session);
    server.join().unwrap();
}

#[test]
fn slow_idle_watch_keeps_connection_and_returns_reusable_revision() {
    // BUG-113. A 60 ms reply arriving on a 600 ms watch's final, short
    // read used to poison the connection even after four valid samples.
    let host = Host::new();
    let mut session = LazySession::new(host.path.clone(), "test_ui", host.dir.join("out"));
    let server = thread::spawn(move || {
        let mut peer = host.handshake();
        let mut slow = false;
        let mut changed = false;
        loop {
            let mut line = String::new();
            if peer.0.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            match req["params"]["op"].as_str().unwrap() {
                "observe" => {
                    if slow {
                        thread::sleep(Duration::from_millis(60));
                    }
                    let mut view = frame();
                    if changed {
                        view["state"]["loaded"] = json!(true);
                    }
                    peer.reply(&req, view);
                }
                "list_windows" => {
                    changed = slow;
                    slow = true;
                    peer.reply(&req, json!({"windows":[{"window":2,"kind":"settings"}]}));
                }
                other => panic!("unexpected op {other}"),
            }
        }
    });
    let first = session.request(json!({"op":"snapshot"}));
    assert_eq!(session.request(json!({"op":"windows"}))["ok"], true);
    let idle = session.request(json!({"op":"snapshot","since":first["revision"],"timeout":0.6}));
    assert_eq!(idle["changed"], false, "{idle}");
    assert_eq!(session.request(json!({"op":"windows"}))["ok"], true);
    let next = session.request(json!({"op":"snapshot","since":idle["revision"],"timeout":0.6}));
    assert_eq!(next["diff"]["state"]["loaded"], json!([null, true]));
    drop(session);
    server.join().unwrap();
}

#[test]
fn timeline_is_pinned_handles_gaps_and_rejects_unannounced_sequence_or_window_changes() {
    use gpui_pilot::client::follow::TimelineReader;
    for (seq, window) in [(6, 2), (5, 3)] {
        let host = Host::new();
        let mut client = SocketClient::connect(&host.path, "test_ui").unwrap();
        let server = thread::spawn(move || {
            let mut peer = host.handshake();
            for (after, cursor, dropped, kind, id) in [
                (None, 1, 0, "start", 2),
                (Some(1), 4, 2, "change", 2),
                (Some(4), seq, 0, "change", window),
            ] {
                let req = peer.next("timeline");
                assert_eq!(req["params"]["after"], json!(after));
                assert_eq!(req["params"]["window"], 2);
                peer.reply(
                    &req,
                    json!({"cursor":cursor,"dropped":dropped,"events":[{
                        "seq":cursor,"t_us":cursor*1000,"kind":kind,"source":"gpui",
                        "window":id,"surface":id,"data":{}
                    }]}),
                );
            }
            peer.closed();
        });
        client.hello().unwrap();
        let mut reader = TimelineReader::new(client, Some(2));
        assert_eq!(reader.read().unwrap()[0]["kind"], "start");
        assert_eq!(reader.read().unwrap()[0]["dropped_before"], 2);
        assert_eq!(reader.read().unwrap_err().code, "disconnected");
        assert_eq!(reader.read().unwrap_err().code, "disconnected");
        drop(reader);
        server.join().unwrap();
    }
}
