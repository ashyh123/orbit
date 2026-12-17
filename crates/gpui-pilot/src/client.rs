//! Native Unix-socket client and stateful review session for `gpui-pilot`.

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::protocol::{
    code, diff, expose, find, has_ref, matches, wait_for_condition, PilotError, ACTIONS,
};

/// Returns true when `err` indicates a broken or unreachable socket transport.
pub fn is_transport_error(err: &PilotError) -> bool {
    err.code == code::DISCONNECTED
}

/// Newline-delimited JSON-RPC client over a local Unix domain socket.
pub struct SocketClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
    poisoned: bool,
    pub default_method: String,
}

impl SocketClient {
    pub fn connect(path: &Path, default_method: impl Into<String>) -> Result<Self, PilotError> {
        let stream = UnixStream::connect(path)
            .map_err(|e| PilotError::disconnected(format!("connect {}: {e}", path.display())))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(|e| PilotError::failed(e.to_string()))?;
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| PilotError::failed(e.to_string()))?;
        let writer = stream
            .try_clone()
            .map_err(|e| PilotError::failed(e.to_string()))?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
            next_id: 1,
            poisoned: false,
            default_method: default_method.into(),
        })
    }

    pub fn hello(&mut self) -> Result<Value, PilotError> {
        self.call("hello", json!({ "protocol": 1 }))
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, PilotError> {
        self.call_with_timeout(method, params, None)
    }

    pub fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, PilotError> {
        if self.poisoned {
            return Err(PilotError::disconnected(
                "connection poisoned after prior timeout or framing error",
            ));
        }
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line =
            serde_json::to_string(&payload).map_err(|e| PilotError::failed(e.to_string()))?;
        line.push('\n');

        if let Some(d) = timeout {
            self.reader
                .get_ref()
                .set_read_timeout(Some(d.max(Duration::from_millis(1))))
                .map_err(|e| PilotError::failed(e.to_string()))?;
        }

        let res = (|| {
            if let Err(e) = self
                .writer
                .write_all(line.as_bytes())
                .and_then(|_| self.writer.flush())
            {
                self.poisoned = true;
                return Err(PilotError::disconnected(format!(
                    "socket write failed: {e}"
                )));
            }

            let mut resp_line = String::new();
            let n = match self.reader.read_line(&mut resp_line) {
                Ok(n) => n,
                Err(e) => {
                    self.poisoned = true;
                    return if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) {
                        Err(PilotError::disconnected("timed out waiting for reply"))
                    } else {
                        Err(PilotError::disconnected(format!("socket read failed: {e}")))
                    };
                }
            };
            if n == 0 {
                self.poisoned = true;
                return Err(PilotError::disconnected("peer closed connection"));
            }
            if !resp_line.ends_with('\n') {
                self.poisoned = true;
                return Err(PilotError::disconnected("unterminated reply line"));
            }
            let resp: Value = serde_json::from_str(resp_line.trim()).map_err(|e| {
                self.poisoned = true;
                PilotError::disconnected(format!("invalid JSON reply: {e}"))
            })?;
            if resp.get("id").and_then(Value::as_u64) != Some(id) {
                self.poisoned = true;
                return Err(PilotError::disconnected(format!(
                    "reply id mismatch: expected {id}"
                )));
            }
            if let Some(err) = resp.get("error").filter(|v| !v.is_null()) {
                let code_str = err.get("code").and_then(Value::as_str).unwrap_or("failed");
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                return Err(match code_str {
                    "bad_request" => PilotError::bad_request(msg),
                    "stale_ref" => PilotError::stale_ref(msg),
                    "disconnected" => PilotError::disconnected(msg),
                    _ => PilotError::failed(msg),
                });
            }
            Ok(resp.get("result").cloned().unwrap_or(Value::Null))
        })();

        if timeout.is_some() {
            let _ = self
                .reader
                .get_ref()
                .set_read_timeout(Some(Duration::from_secs(30)));
        }
        res
    }

    pub fn call_ui(&mut self, params: Value) -> Result<Value, PilotError> {
        self.call_ui_with_timeout(params, None)
    }

    pub fn call_ui_with_timeout(
        &mut self,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, PilotError> {
        let method = self.default_method.clone();
        self.call_with_timeout(&method, params, timeout)
    }
}

fn error_map(err: &PilotError) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("ok".to_owned(), Value::Bool(false));
    out.insert("code".to_owned(), Value::String(err.code.to_owned()));
    out.insert("error".to_owned(), Value::String(err.to_string()));
    out
}

fn dump_compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())
}

fn poll_until_deadline<T, F>(deadline: Instant, label: &str, mut f: F) -> Result<T, PilotError>
where
    F: FnMut(Instant) -> Result<Option<T>, PilotError>,
{
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PilotError::failed(format!("timed out waiting for {label}")));
        }
        if let Some(val) = f(deadline)? {
            if Instant::now() > deadline {
                return Err(PilotError::failed(format!("timed out waiting for {label}")));
            }
            return Ok(val);
        }
        let remaining_after = deadline.saturating_duration_since(Instant::now());
        if remaining_after.is_zero() {
            return Err(PilotError::failed(format!("timed out waiting for {label}")));
        }
        std::thread::sleep(Duration::from_millis(25).min(remaining_after));
    }
}

/// Stateful UI review session that keeps private guard tokens off the wire output
/// and writes `steps.json`, `report.md`, and screenshots to `out_dir`.
pub struct Session {
    pub client: SocketClient,
    pub out_dir: PathBuf,
    frame: Option<Value>,
    revision: u64,
    session_tag: String,
    trace: Vec<Value>,
    notes: Vec<Value>,
    last_diff: Value,
    selected_window: Option<u64>,
    transport_failed: bool,
}

impl Session {
    pub fn new(client: SocketClient, out_dir: PathBuf) -> Result<Self, PilotError> {
        fs::create_dir_all(&out_dir)
            .map_err(|e| PilotError::failed(format!("mkdir {}: {e}", out_dir.display())))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let session_tag = format!("{:08x}.", (nanos as u32) ^ std::process::id());
        Ok(Self {
            client,
            out_dir,
            frame: None,
            revision: 0,
            session_tag,
            trace: Vec::new(),
            notes: Vec::new(),
            last_diff: json!({}),
            selected_window: None,
            transport_failed: false,
        })
    }

    fn with_window(&self, mut params: Value) -> Value {
        if let Some(id) = self.selected_window {
            if let Some(obj) = params.as_object_mut() {
                obj.insert("window".to_owned(), json!(id));
            }
        }
        params
    }

    pub fn transport_broken(&self) -> bool {
        self.transport_failed
    }

    pub fn replace_client(&mut self, client: SocketClient) {
        self.client = client;
        self.frame = None;
        self.selected_window = None;
        self.last_diff = json!({});
        self.transport_failed = false;
        self.revision += 1;
    }

    fn call_ui(&mut self, params: Value) -> Result<Value, PilotError> {
        self.call_ui_with_timeout(params, None)
    }

    fn call_ui_with_timeout(
        &mut self,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, PilotError> {
        match self.client.call_ui_with_timeout(params, timeout) {
            Ok(val) => {
                self.transport_failed = false;
                Ok(val)
            }
            Err(err) => {
                if is_transport_error(&err) || err.message == "timed out waiting for reply" {
                    self.transport_failed = true;
                    self.frame = None;
                }
                Err(err)
            }
        }
    }

    pub fn observe(
        &mut self,
        capture: bool,
        after: Option<(u64, u64)>,
        timeout: Duration,
    ) -> Result<Value, PilotError> {
        self.observe_until(capture, after, Instant::now() + timeout)
    }

    fn observe_until(
        &mut self,
        capture: bool,
        after: Option<(u64, u64)>,
        deadline: Instant,
    ) -> Result<Value, PilotError> {
        let mut result = poll_until_deadline(deadline, "new GPUI frame", |dl| {
            let remaining = dl.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PilotError::failed("timed out waiting for new GPUI frame"));
            }
            let params = self.with_window(json!({ "op": "observe", "capture": capture }));
            let res = self.call_ui_with_timeout(params, Some(remaining))?;
            let Some(ready) = res.get("ready").and_then(Value::as_bool) else {
                self.transport_failed = true;
                self.frame = None;
                return Err(PilotError::failed("Unexpected response shape for observe"));
            };
            if !ready {
                return Ok(None);
            }
            if let Some((surf, prev_frame)) = after {
                let cur_surf = res.get("surface").and_then(Value::as_u64).unwrap_or(0);
                let cur_frame = res.get("frame").and_then(Value::as_u64).unwrap_or(0);
                if cur_surf == surf && cur_frame <= prev_frame {
                    return Ok(None);
                }
            }
            Ok(Some(res))
        })?;

        if capture {
            let png_b64 = result
                .as_object_mut()
                .and_then(|m| m.remove("png"))
                .and_then(|v| v.as_str().map(ToOwned::to_owned))
                .unwrap_or_default();
            let bytes = STANDARD
                .decode(png_b64.as_bytes())
                .map_err(|_| PilotError::failed("Missing or invalid screenshot"))?;
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(PilotError::failed("Missing or invalid screenshot"));
            }
            let filename = format!("{:03}.png", self.trace.len() + 1);
            let path = self.out_dir.join(&filename);
            fs::write(&path, &bytes)
                .map_err(|e| PilotError::failed(format!("write {}: {e}", path.display())))?;
            result["screenshot"] = Value::String(filename);
        } else if let Some(m) = result.as_object_mut() {
            m.remove("png");
        }

        self.frame = Some(result.clone());
        self.revision += 1;
        Ok(expose(&result, self.revision, &self.session_tag))
    }

    pub fn settle(&mut self) -> Result<(), PilotError> {
        let mut previous: Option<Value> = None;
        let deadline = Instant::now() + Duration::from_secs(3);
        poll_until_deadline(deadline, "stable UI layout", |dl| {
            self.observe_until(false, None, dl)?;
            let frame = self.frame.as_ref().unwrap();
            let nodes_sig: Vec<Value> = frame
                .get("nodes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|n| {
                            json!([
                                n.get("key"),
                                n.get("token"),
                                n.get("bounds"),
                                n.get("focused")
                            ])
                        })
                        .collect()
                })
                .unwrap_or_default();
            let signature = json!([
                frame.get("window"),
                frame.get("surface"),
                frame.get("layer"),
                frame.get("focus"),
                frame.get("state"),
                nodes_sig
            ]);
            let same = previous.as_ref() == Some(&signature);
            previous = Some(signature);
            Ok(same.then_some(()))
        })
    }

    fn list_windows_raw(&mut self) -> Result<Value, PilotError> {
        let res = self.call_ui(json!({ "op": "list_windows" }))?;
        if res.get("windows").and_then(Value::as_array).is_none() {
            self.transport_failed = true;
            self.frame = None;
            return Err(PilotError::failed(
                "Unexpected response shape for list_windows",
            ));
        }
        Ok(res)
    }

    pub fn windows(&mut self) -> Result<Value, PilotError> {
        let mut res = self.list_windows_raw()?;
        if let Some(obj) = res.as_object_mut() {
            obj.insert("selected_window".to_owned(), json!(self.selected_window));
        }
        Ok(res)
    }

    pub fn select_window(&mut self, mut args: Map<String, Value>) -> Result<Value, PilotError> {
        for key in args.keys() {
            if key != "window" {
                return Err(PilotError::bad_request(format!(
                    "Unknown select_window field: {key}"
                )));
            }
        }
        let target = match args.remove("window") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| {
                PilotError::bad_request("window must be an unsigned integer or null")
            })?),
        };
        if let Some(id) = target {
            let listing = self.list_windows_raw()?;
            let found = listing
                .get("windows")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|w| w.get("window").and_then(Value::as_u64) == Some(id))
                });
            if !found {
                return Err(PilotError::stale_ref(
                    "Requested window is no longer available. List windows again.",
                ));
            }
        }
        self.selected_window = target;
        self.frame = None;
        let mut frame = self.observe(false, None, Duration::from_secs(5))?;
        if let Some(obj) = frame.as_object_mut() {
            obj.insert("selected_window".to_owned(), json!(self.selected_window));
        }
        Ok(frame)
    }

    fn summary(&self) -> Map<String, Value> {
        let mut out = Map::new();
        if let Some(frame) = &self.frame {
            for k in ["layer", "focus", "state", "screenshot"] {
                if let Some(v) = frame.get(k) {
                    out.insert(k.to_owned(), v.clone());
                }
            }
        }
        out
    }

    pub fn expect(&mut self, mut args: Map<String, Value>) -> Result<Value, PilotError> {
        let timeout_secs = match args.remove("timeout") {
            Some(v) => v
                .as_f64()
                .ok_or_else(|| PilotError::bad_request("timeout must be a number"))?,
            None => 5.0,
        };
        if !(timeout_secs > 0.0 && timeout_secs <= 60.0) {
            return Err(PilotError::bad_request("timeout must be in (0, 60]"));
        }
        let condition = Value::Object(args);
        let label = dump_compact(&condition);
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs);
        poll_until_deadline(deadline, &label, |dl| {
            let exposed = self.observe_until(false, None, dl)?;
            if matches(&exposed, &condition)? {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })?;
        let mut out = self.summary();
        out.insert("verified".to_owned(), condition);
        Ok(Value::Object(out))
    }

    pub fn wait_for(&mut self, mut args: Map<String, Value>) -> Result<Value, PilotError> {
        for key in args.keys() {
            if !matches!(key.as_str(), "target" | "state" | "timeout") {
                return Err(PilotError::bad_request(format!(
                    "Unknown wait_for field: {key}"
                )));
            }
        }
        let target = args
            .remove("target")
            .ok_or_else(|| PilotError::bad_request("wait_for requires a target selector"))?;
        let state = match args.remove("state") {
            Some(v) => v
                .as_str()
                .ok_or_else(|| PilotError::bad_request("state must be a string"))?
                .to_owned(),
            None => "visible".to_owned(),
        };
        let timeout_secs = match args.remove("timeout") {
            Some(v) => v
                .as_f64()
                .ok_or_else(|| PilotError::bad_request("timeout must be a number"))?,
            None => 5.0,
        };
        if !(timeout_secs > 0.0 && timeout_secs <= 60.0) {
            return Err(PilotError::bad_request("timeout must be in (0, 60]"));
        }
        let (condition, effective_target) = wait_for_condition(&target, &state)?;
        let label = format!("{} to be {state}", dump_compact(&target));
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs);
        let exposed = poll_until_deadline(deadline, &label, |dl| {
            let exposed = self.observe_until(false, None, dl)?;
            Ok(matches(&exposed, &condition)?.then_some(exposed))
        })?;
        let nodes = exposed
            .get("nodes")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let matched = find(nodes, &effective_target)?;
        let mut out = self.summary();
        out.insert(
            "waited".to_owned(),
            json!({ "target": target, "state": state }),
        );
        out.insert("matches".to_owned(), Value::Array(matched));
        Ok(Value::Object(out))
    }

    /// Dispatch exactly one action to the host (never auto-retried).
    pub fn action(&mut self, op: &str, mut args: Map<String, Value>) -> Result<Value, PilotError> {
        self.last_diff = json!({});
        if self.frame.is_none() {
            return Err(PilotError::bad_request("Observe before acting"));
        }
        let mut target = args.remove("target").unwrap_or(Value::Null);
        if target.is_null() && matches!(op, "press" | "resize") {
            target = json!({ "role": "Window" });
        }
        if target.is_null() && op == "type" {
            target = json!({ "role": "TextInput", "focused": true });
        }
        if !has_ref(&target) {
            self.settle()?;
        }
        let before = self.frame.clone().unwrap();
        let exposed = expose(&before, self.revision, &self.session_tag);
        let nodes = exposed
            .get("nodes")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let found = find(nodes, &target)?;
        if found.len() != 1 {
            return Err(PilotError::bad_request(format!(
                "Expected one visible target, found {}",
                found.len()
            )));
        }
        let matched = &found[0];
        let matched_ref = matched.get("ref").and_then(Value::as_str).unwrap_or("");
        let index = nodes
            .iter()
            .position(|n| n.get("ref").and_then(Value::as_str) == Some(matched_ref))
            .ok_or_else(|| PilotError::stale_ref("Target vanished"))?;
        let raw_node = &before["nodes"][index];
        if args.contains_key("guard") {
            return Err(PilotError::bad_request("Guard is internal"));
        }
        let guard = json!({
            "surface": before["surface"],
            "token": raw_node["token"],
        });
        let mut payload = args;
        payload.insert("op".to_owned(), Value::String(op.to_owned()));
        payload.insert("guard".to_owned(), guard);

        // Single write: never retry an action.
        let ack = self.call_ui(self.with_window(Value::Object(payload)))?;
        if ack.get("dispatched").and_then(Value::as_bool) != Some(true) {
            return Err(PilotError::failed("Missing dispatch acknowledgement"));
        }
        let prev_surface = before.get("surface").and_then(Value::as_u64).unwrap_or(0);
        let ack_frame = ack.get("frame").and_then(Value::as_u64).unwrap_or(0);
        let mut closed_window: Option<u64> = None;
        let post = self
            .observe(
                false,
                Some((prev_surface, ack_frame)),
                Duration::from_secs(5),
            )
            .and_then(|_| self.settle());
        if let Err(err) = post {
            if err.code == code::STALE_REF {
                if let Some(pinned) = self.selected_window {
                    let listing = self.list_windows_raw()?;
                    let still_open = listing
                        .get("windows")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter()
                                .any(|w| w.get("window").and_then(Value::as_u64) == Some(pinned))
                        });
                    if !still_open {
                        closed_window = Some(pinned);
                        self.selected_window = None;
                        self.frame = None;
                        self.observe(false, None, Duration::from_secs(5))?;
                        self.settle()?;
                    } else {
                        return Err(err);
                    }
                } else {
                    return Err(err);
                }
            } else {
                return Err(err);
            }
        }
        let after = self.frame.as_ref().unwrap();
        self.last_diff = diff(&before, after);

        let mut out = self.summary();
        out.insert(
            "dispatched".to_owned(),
            matched.get("id").cloned().unwrap_or(Value::Null),
        );
        out.insert("diff".to_owned(), self.last_diff.clone());
        if let Some(closed) = closed_window {
            out.insert("window_closed".to_owned(), json!(closed));
            out.insert("selected_window".to_owned(), Value::Null);
        }
        Ok(Value::Object(out))
    }

    pub fn execute(&mut self, op: &str, args: Map<String, Value>) -> Result<Value, PilotError> {
        if ACTIONS.contains(&op) {
            return self.action(op, args);
        }
        if op == "windows" && args.is_empty() {
            return self.windows();
        }
        if op == "select_window" {
            return self.select_window(args);
        }
        if op == "expect" {
            return self.expect(args);
        }
        if op == "wait_for" {
            return self.wait_for(args);
        }
        if op == "find" && args.len() == 1 && args.contains_key("target") {
            let target = args.get("target").unwrap();
            if !has_ref(target) {
                self.settle()?;
            }
            let frame = self
                .frame
                .as_ref()
                .ok_or_else(|| PilotError::bad_request("Observe before finding"))?;
            let exposed = expose(frame, self.revision, &self.session_tag);
            let nodes = exposed
                .get("nodes")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            return Ok(json!({ "matches": find(nodes, target)? }));
        }
        if op == "diff" && args.is_empty() {
            return Ok(self.last_diff.clone());
        }
        if matches!(op, "snapshot" | "screenshot") && args.is_empty() {
            self.settle()?;
            return self.observe(op == "screenshot", None, Duration::from_secs(5));
        }
        if op == "note" {
            for k in args.keys() {
                if !matches!(k.as_str(), "kind" | "text" | "priority") {
                    return Err(PilotError::bad_request(format!("Unknown note field: {k}")));
                }
            }
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("");
            if !matches!(kind, "defect" | "friction" | "unverified" | "task") {
                return Err(PilotError::bad_request(
                    "kind must be defect, friction, unverified or task",
                ));
            }
            let text = args.get("text").and_then(Value::as_str).unwrap_or("");
            if text.trim().is_empty() {
                return Err(PilotError::bad_request("Missing note text"));
            }
            let priority = args.get("priority").and_then(Value::as_str).unwrap_or("P2");
            if !matches!(priority, "P0" | "P1" | "P2" | "P3") {
                return Err(PilotError::bad_request("priority must be P0..P3"));
            }
            self.notes.push(json!({
                "kind": kind,
                "text": text,
                "priority": priority,
                "step": self.trace.len() + 1,
            }));
            return Ok(json!({ "recorded": self.notes.len() }));
        }
        Err(PilotError::bad_request(format!(
            "Unknown operation or unexpected arguments: {op}"
        )))
    }

    pub fn request(&mut self, command: Value) -> Value {
        let Some(obj) = command.as_object() else {
            return Value::Object(error_map(&PilotError::bad_request(
                "Expected a JSON object",
            )));
        };
        let raw_op = obj.get("op").and_then(Value::as_str).unwrap_or("");
        let op = raw_op.strip_prefix("ui.").unwrap_or(raw_op).to_owned();
        let mut args = obj.clone();
        args.remove("op");

        let step = self.trace.len() + 1;
        let start = Instant::now();
        let mut result_map = match self.execute(&op, args.clone()) {
            Ok(Value::Object(m)) => {
                let mut out = m;
                out.insert("ok".to_owned(), Value::Bool(true));
                out
            }
            Ok(other) => {
                let mut out = Map::new();
                out.insert("ok".to_owned(), Value::Bool(true));
                out.insert("result".to_owned(), other);
                out
            }
            Err(err) => {
                let mut out = error_map(&err);
                if !self.transport_failed
                    && (ACTIONS.contains(&op.as_str()) || op == "expect" || op == "wait_for")
                {
                    match self.observe(true, None, Duration::from_secs(5)) {
                        Ok(_) => {
                            for (k, v) in self.summary() {
                                out.insert(k, v);
                            }
                        }
                        Err(ev_err) => {
                            out.insert(
                                "evidence_error".to_owned(),
                                Value::String(ev_err.to_string()),
                            );
                        }
                    }
                }
                out
            }
        };

        let elapsed_ms = (start.elapsed().as_secs_f64() * 10000.0).round() / 10.0;
        let mut record = result_map.clone();
        record.insert("step".to_owned(), json!(step));
        record.insert("op".to_owned(), Value::String(op.clone()));
        record.insert("args".to_owned(), Value::Object(args));
        record.insert("elapsed_ms".to_owned(), json!(elapsed_ms));
        if ACTIONS.contains(&op.as_str()) || op == "expect" || op == "wait_for" {
            if let Some(frame) = &self.frame {
                let exposed = expose(frame, self.revision, &self.session_tag);
                if let Some(nodes) = exposed.get("nodes") {
                    record.insert("after".to_owned(), nodes.clone());
                }
            }
        }
        self.trace.push(Value::Object(record));
        if let Err(save_err) = self.save() {
            result_map.insert("save_error".to_owned(), Value::String(save_err.to_string()));
            if result_map.get("ok").and_then(Value::as_bool) == Some(true) {
                result_map.insert("ok".to_owned(), Value::Bool(false));
                result_map.insert("code".to_owned(), Value::String(save_err.code.to_owned()));
                result_map.insert("error".to_owned(), Value::String(save_err.to_string()));
            }
        }

        result_map.insert("step".to_owned(), json!(step));
        Value::Object(result_map)
    }

    pub fn report_path(&self) -> PathBuf {
        self.out_dir.join("report.md")
    }

    pub fn save(&self) -> Result<(), PilotError> {
        let steps_json = serde_json::to_string_pretty(&self.trace)
            .map_err(|e| PilotError::failed(e.to_string()))?;
        fs::write(self.out_dir.join("steps.json"), steps_json)
            .map_err(|e| PilotError::failed(e.to_string()))?;

        let actions_ok = self
            .trace
            .iter()
            .filter(|s| {
                s.get("op")
                    .and_then(Value::as_str)
                    .is_some_and(|op| ACTIONS.contains(&op))
                    && s.get("ok").and_then(Value::as_bool) == Some(true)
            })
            .count();
        let checks: Vec<&Value> = self
            .trace
            .iter()
            .filter(|s| s.get("op").and_then(Value::as_str) == Some("expect"))
            .collect();
        let checks_ok = checks
            .iter()
            .filter(|s| s.get("ok").and_then(Value::as_bool) == Some(true))
            .count();
        let failed = self
            .trace
            .iter()
            .filter(|s| s.get("ok").and_then(Value::as_bool) != Some(true))
            .count();

        let mut lines = vec![
            "# GPUI Pilot UI Review".to_owned(),
            String::new(),
            format!(
                "Dispatched {actions_ok} actions, assertions passed {checks_ok}/{}, failed requests {failed}.",
                checks.len()
            ),
            String::new(),
            "Elapsed time covers tool execution only. Always verify outcomes with `expect`.".to_owned(),
            String::new(),
        ];

        for (kind, title) in [
            ("defect", "Defects"),
            ("friction", "Friction"),
            ("unverified", "Unverified"),
            ("task", "Task & Path"),
        ] {
            let mut group: Vec<&Value> = self
                .notes
                .iter()
                .filter(|n| n.get("kind").and_then(Value::as_str) == Some(kind))
                .collect();
            if !group.is_empty() {
                group.sort_by_key(|n| n.get("priority").and_then(Value::as_str).unwrap_or("P2"));
                lines.push(format!("## {title}"));
                lines.push(String::new());
                for n in group {
                    let prio = n.get("priority").and_then(Value::as_str).unwrap_or("P2");
                    let step = n.get("step").and_then(Value::as_u64).unwrap_or(0);
                    let text = n.get("text").and_then(Value::as_str).unwrap_or("");
                    if kind == "task" {
                        lines.push(format!("- step {step} · {text}"));
                    } else {
                        lines.push(format!("- {prio} · step {step} · {text}"));
                    }
                }
                lines.push(String::new());
            }
        }

        lines.push("## Steps".to_owned());
        lines.push(String::new());
        for s in &self.trace {
            let op = s.get("op").and_then(Value::as_str).unwrap_or("");
            if op == "note" {
                continue;
            }
            let step = s.get("step").and_then(Value::as_u64).unwrap_or(0);
            let args = s.get("args").map(dump_compact).unwrap_or_default();
            let effect = s
                .get("error")
                .or_else(|| s.get("dispatched"))
                .and_then(Value::as_str)
                .unwrap_or(if op == "expect" {
                    "verified"
                } else if op == "wait_for" {
                    "waited"
                } else {
                    "observed"
                });
            lines.push(format!("- {step} · `{op} {args}` · {effect}"));
            if let Some(shot) = s.get("screenshot").and_then(Value::as_str) {
                lines.push(String::new());
                lines.push(format!("![Step {step}]({shot})"));
                lines.push(String::new());
            }
        }

        fs::write(self.report_path(), format!("{}\n", lines.join("\n")))
            .map_err(|e| PilotError::failed(e.to_string()))?;
        Ok(())
    }
}

/// Lazily connects a `Session` on the first request and reconnects the transport after a
/// transport error while preserving review state (`trace`, `notes`, `out_dir`, step numbering).
pub struct LazySession {
    socket: PathBuf,
    method: String,
    out_dir: PathBuf,
    session: Option<Session>,
    needs_reconnect: bool,
}

impl LazySession {
    pub fn new(socket: PathBuf, method: impl Into<String>, out_dir: PathBuf) -> Self {
        Self {
            socket,
            method: method.into(),
            out_dir,
            session: None,
            needs_reconnect: false,
        }
    }

    pub fn request(&mut self, command: Value) -> Value {
        if self.session.is_none() || self.needs_reconnect {
            let mut client = match SocketClient::connect(&self.socket, self.method.clone()) {
                Ok(c) => c,
                Err(err) => return Value::Object(error_map(&err)),
            };
            if let Err(err) = client.hello() {
                return Value::Object(error_map(&err));
            }
            if let Some(session) = self.session.as_mut() {
                session.replace_client(client);
            } else {
                let session = match Session::new(client, self.out_dir.clone()) {
                    Ok(s) => s,
                    Err(err) => return Value::Object(error_map(&err)),
                };
                self.session = Some(session);
            }
            self.needs_reconnect = false;
        }
        let out = self.session.as_mut().unwrap().request(command);
        if self.session.as_ref().is_some_and(Session::transport_broken) {
            self.needs_reconnect = true;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_path(prefix: &str, ext: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "gpui-pilot-client-{prefix}-{}-{seq}{ext}",
            std::process::id()
        ))
    }

    fn spawn_mock_server<F>(name: &str, handler: F) -> (PathBuf, thread::JoinHandle<()>)
    where
        F: FnOnce(UnixStream) + Send + 'static,
    {
        let sock = temp_path(name, ".sock");
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind mock socket");
        let handle = thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                handler(stream);
            }
        });
        (sock, handle)
    }

    fn read_req(reader: &mut BufReader<UnixStream>) -> Option<Value> {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        serde_json::from_str(line.trim()).ok()
    }

    fn write_resp(writer: &mut UnixStream, resp: Value) {
        let mut s = serde_json::to_string(&resp).unwrap();
        s.push('\n');
        let _ = writer.write_all(s.as_bytes());
        let _ = writer.flush();
    }

    fn sample_frame(frame_num: u64) -> Value {
        json!({
            "ready": true,
            "window": 1,
            "surface": 10,
            "frame": frame_num,
            "layer": "primary",
            "focus": "url-bar",
            "state": {},
            "nodes": [
                {
                    "id": "btn",
                    "key": "btn",
                    "role": "Button",
                    "label": "Go",
                    "token": 42,
                    "bounds": { "x": 10.0, "y": 10.0, "w": 40.0, "h": 24.0 },
                    "visible": true,
                    "enabled": true,
                    "focused": false,
                    "hit": true
                }
            ]
        })
    }

    #[test]
    fn timeout_poisons_connection_even_after_late_reply() {
        let (sock, handle) = spawn_mock_server("timeout-poison", |stream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let req1 = read_req(&mut reader).unwrap();
            let id1 = req1["id"].as_u64().unwrap();
            // Delay longer than the client's 30ms timeout, then send a late complete reply.
            thread::sleep(Duration::from_millis(90));
            write_resp(&mut writer, json!({ "id": id1, "result": sample_frame(1) }));
            // Keep socket open briefly to ensure client does not send a second request.
            thread::sleep(Duration::from_millis(50));
        });

        let mut client = SocketClient::connect(&sock, "dev_verify_ui").unwrap();
        let err1 = client
            .call_with_timeout(
                "dev_verify_ui",
                json!({ "op": "observe", "capture": false }),
                Some(Duration::from_millis(30)),
            )
            .unwrap_err();
        assert_eq!(err1.code, code::DISCONNECTED);
        assert!(client.poisoned);

        // Wait past the late reply, then verify subsequent call is rejected immediately as poisoned.
        thread::sleep(Duration::from_millis(100));
        let err2 = client.call_ui(json!({ "op": "list_windows" })).unwrap_err();
        assert_eq!(err2.code, code::DISCONNECTED);
        assert!(err2.message.contains("poisoned"));

        handle.join().unwrap();
        let _ = fs::remove_file(&sock);
    }

    #[test]
    fn partial_unterminated_line_poisons_connection() {
        let (sock, handle) = spawn_mock_server("partial-line", |stream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let _req = read_req(&mut reader).unwrap();
            // Write partial JSON without trailing newline and close socket.
            let _ = writer.write_all(br#"{"id":1,"result":{"ready":true}"#);
            let _ = writer.flush();
        });

        let mut client = SocketClient::connect(&sock, "dev_verify_ui").unwrap();
        let err1 = client.call_ui(json!({ "op": "list_windows" })).unwrap_err();
        assert_eq!(err1.code, code::DISCONNECTED);
        assert!(client.poisoned);

        let err2 = client.call_ui(json!({ "op": "list_windows" })).unwrap_err();
        assert_eq!(err2.code, code::DISCONNECTED);
        assert!(err2.message.contains("poisoned"));

        handle.join().unwrap();
        let _ = fs::remove_file(&sock);
    }

    #[test]
    fn mismatched_reply_id_poisons_connection() {
        let (sock, handle) = spawn_mock_server("id-mismatch", |stream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let req = read_req(&mut reader).unwrap();
            let id = req["id"].as_u64().unwrap();
            write_resp(
                &mut writer,
                json!({ "id": id + 99, "result": { "windows": [] } }),
            );
        });

        let mut client = SocketClient::connect(&sock, "dev_verify_ui").unwrap();
        let err1 = client.call_ui(json!({ "op": "list_windows" })).unwrap_err();
        assert_eq!(err1.code, code::DISCONNECTED);
        assert!(client.poisoned);

        let err2 = client.call_ui(json!({ "op": "list_windows" })).unwrap_err();
        assert_eq!(err2.code, code::DISCONNECTED);
        assert!(err2.message.contains("poisoned"));

        handle.join().unwrap();
        let _ = fs::remove_file(&sock);
    }

    #[test]
    fn windows_rejects_snapshot_shape_without_leaking_fields() {
        let (sock, handle) = spawn_mock_server("windows-shape", |stream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let req1 = read_req(&mut reader).unwrap();
            write_resp(
                &mut writer,
                json!({
                    "id": req1["id"],
                    "result": {
                        "ready": true,
                        "nodes": [{ "id": "secret-node" }],
                        "screenshot": "001.png"
                    }
                }),
            );
        });

        let out_dir = temp_path("windows-shape-out", "");
        let client = SocketClient::connect(&sock, "dev_verify_ui").unwrap();
        let mut session = Session::new(client, out_dir.clone()).unwrap();
        let err = session.windows().unwrap_err();
        assert_eq!(err.code, code::FAILED);
        assert!(!err.message.contains("nodes"));
        assert!(!err.message.contains("screenshot"));
        assert!(!err.message.contains("secret-node"));
        assert!(session.transport_broken());

        handle.join().unwrap();
        let _ = fs::remove_file(&sock);
        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn request_after_timeout_skips_dirty_evidence_and_replace_client_preserves_trace() {
        let req_count = Arc::new(AtomicUsize::new(0));
        let req_count_srv = Arc::clone(&req_count);
        let (sock1, handle1) = spawn_mock_server("session-timeout-1", move |stream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            // 1..3. Initial snapshot: settle() (2 observes) + final observe()
            for _ in 0..3 {
                if let Some(req) = read_req(&mut reader) {
                    req_count_srv.fetch_add(1, Ordering::SeqCst);
                    write_resp(
                        &mut writer,
                        json!({ "id": req["id"], "result": sample_frame(1) }),
                    );
                }
            }
            // 4. expect -> observe_until times out on server
            if let Some(_req) = read_req(&mut reader) {
                req_count_srv.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(120));
            }
            // Drain any unexpected extra requests (there should be none!)
            while read_req(&mut reader).is_some() {
                req_count_srv.fetch_add(1, Ordering::SeqCst);
            }
        });

        let out_dir = temp_path("session-trace-out", "");
        let client1 = SocketClient::connect(&sock1, "dev_verify_ui").unwrap();
        let mut session = Session::new(client1, out_dir.clone()).unwrap();

        // Populate initial frame via observe.
        let snap = session.request(json!({ "op": "snapshot" }));
        assert_eq!(snap["ok"], true);
        assert_eq!(session.trace.len(), 1);

        // Expect with short timeout triggers read timeout -> transport_failed = true,
        // frame = None, and failure evidence observe MUST be skipped.
        let exp = session.request(json!({
            "op": "expect",
            "layer": "modal",
            "timeout": 0.04
        }));
        assert_eq!(exp["ok"], false);
        assert_eq!(exp["code"], code::DISCONNECTED);
        assert!(exp.get("evidence_error").is_none());
        assert!(session.transport_broken());
        assert!(session.frame.is_none());
        assert_eq!(session.trace.len(), 2);

        // Reconnect via replace_client (drops sock1 client so server drain loop exits) and verify trace is preserved.
        let (sock2, handle2) = spawn_mock_server("session-timeout-2", |stream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            if let Some(req) = read_req(&mut reader) {
                write_resp(
                    &mut writer,
                    json!({ "id": req["id"], "result": { "windows": [{ "window": 1 }] } }),
                );
            }
        });
        let client2 = SocketClient::connect(&sock2, "dev_verify_ui").unwrap();
        session.replace_client(client2);

        handle1.join().unwrap();
        // Exactly 4 requests hit sock1: 3 for snapshot (settle + observe) + 1 timed-out expect observe (no evidence observe).
        assert_eq!(req_count.load(Ordering::SeqCst), 4);
        let _ = fs::remove_file(&sock1);

        assert!(!session.transport_broken());
        assert_eq!(session.trace.len(), 2);

        let win = session.request(json!({ "op": "windows" }));
        assert_eq!(win["ok"], true);
        assert_eq!(session.trace.len(), 3);
        assert_eq!(win["step"], 3);

        handle2.join().unwrap();
        let _ = fs::remove_file(&sock2);
        let _ = fs::remove_dir_all(&out_dir);
    }
}
