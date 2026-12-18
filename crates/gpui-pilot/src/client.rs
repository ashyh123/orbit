//! Native Unix-socket client and stateful review session for `gpui-pilot`.

pub mod follow;
mod observe;
use observe::{timeout, Expectation};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::protocol::{
    code, diff, expose, find, has_ref, matches, wait_for_condition, PilotError, ACTIONS,
};

mod wire;
pub use wire::{is_transport_error, SocketClient};

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    NotSent,
    Unknown,
    Rejected,
    Dispatched,
    Verified,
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
    outcome: Outcome,
    selected_window: Option<u64>,
    selection_required: bool,
}

impl Session {
    pub fn new(client: SocketClient, out_dir: PathBuf) -> Result<Self, PilotError> {
        fs::create_dir_all(&out_dir)
            .map_err(|e| PilotError::failed(format!("mkdir {}: {e}", out_dir.display())))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        static SESSION: AtomicU64 = AtomicU64::new(0);
        let session_tag = format!(
            "{:x}.{nanos:x}.{:x}.",
            std::process::id(),
            SESSION.fetch_add(1, Ordering::Relaxed)
        );
        Ok(Self {
            client,
            out_dir,
            frame: None,
            revision: 0,
            session_tag,
            trace: Vec::new(),
            notes: Vec::new(),
            last_diff: json!({}),
            outcome: Outcome::NotSent,
            selected_window: None,
            selection_required: false,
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
        self.client.broken()
    }

    fn invalidate_observation(&mut self) {
        self.frame = None;
        self.last_diff = json!({});
        // Window IDs may be recycled after a host restart. Never implicitly
        // route an operation intended for a secondary window to the primary.
        self.selection_required |= self.selected_window.take().is_some();
        self.revision += 1;
    }

    pub fn replace_client(&mut self, client: SocketClient) {
        self.client = client;
        self.invalidate_observation();
    }

    fn ensure_connected(&mut self) -> Result<(), PilotError> {
        if self.transport_broken() {
            self.replace_client(self.client.reconnect()?);
        }
        Ok(())
    }

    fn call_ui(&mut self, params: Value) -> Result<Value, PilotError> {
        self.call_ui_with_timeout(params, None)
    }

    fn call_ui_with_timeout(
        &mut self,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, PilotError> {
        let reply = self.client.call_ui_with_timeout(params, timeout);
        if self.transport_broken() {
            self.invalidate_observation();
        }
        reply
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
        if self.selection_required {
            return Err(PilotError::stale_ref(
                "Connection changed. Use select_window to choose a window or null for primary.",
            ));
        }
        let mut result = match poll_until_deadline(deadline, "new GPUI frame", |dl| {
            let remaining = dl.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PilotError::failed("timed out waiting for new GPUI frame"));
            }
            let params = self.with_window(json!({ "op": "observe", "capture": capture }));
            let res = self.call_ui_with_timeout(params, Some(remaining))?;
            if res.get("ready").and_then(Value::as_bool) != Some(true) {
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
        }) {
            Ok(res) => res,
            Err(err) if err.code == code::STALE_REF => {
                if let Some(pinned) = self.selected_window {
                    let listing = self.call_ui(json!({ "op": "list_windows" }))?;
                    if !window_in_listing(&listing, pinned) {
                        self.selected_window = None;
                        self.frame = None;
                        self.selection_required = true;
                        return Err(PilotError::stale_ref(
                            "Pinned window is no longer available. Use select_window to choose a window or null for primary.",
                        ));
                    }
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };

        if capture {
            let png_b64 = result
                .as_object_mut()
                .and_then(|m| m.remove("png"))
                .and_then(|v| v.as_str().map(ToOwned::to_owned))
                .unwrap_or_default();
            let Some(bytes) = STANDARD
                .decode(png_b64.as_bytes())
                .ok()
                .filter(|bytes| bytes.starts_with(b"\x89PNG\r\n\x1a\n"))
            else {
                self.client.invalidate();
                self.invalidate_observation();
                return Err(PilotError::disconnected("Missing or invalid screenshot"));
            };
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

    pub fn windows(&mut self) -> Result<Value, PilotError> {
        let mut res = self.call_ui(json!({ "op": "list_windows" }))?;
        if let Some(pinned) = self.selected_window {
            if !window_in_listing(&res, pinned) {
                self.selected_window = None;
                self.frame = None;
                self.selection_required = true;
            }
        }
        res["selected_window"] = json!(self.selected_window);
        if self.selection_required {
            res["selection_required"] = json!(true);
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
        if self.selection_required && !args.contains_key("window") {
            return Err(PilotError::bad_request(
                "After reconnect, specify window or explicit null",
            ));
        }
        let target = match args.remove("window") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| {
                PilotError::bad_request("window must be an unsigned integer or null")
            })?),
        };
        if let Some(id) = target {
            let listing = self.call_ui(json!({ "op": "list_windows" }))?;
            if !window_in_listing(&listing, id) {
                return Err(PilotError::stale_ref(
                    "Requested window is no longer available. List windows again.",
                ));
            }
        }
        self.selection_required = false;
        self.selected_window = target;
        self.last_diff = json!({});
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
            out.insert("revision".into(), json!(self.revision));
            for k in ["window", "surface", "layer", "focus", "state", "screenshot"] {
                if let Some(v) = frame.get(k) {
                    out.insert(k.to_owned(), v.clone());
                }
            }
        }
        out
    }

    pub fn expect(&mut self, args: Map<String, Value>) -> Result<Value, PilotError> {
        let condition = Expectation::parse(Value::Object(args))?.verify(self)?;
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
        let timeout = timeout(&mut args)?;
        let (condition, effective_target) = wait_for_condition(&target, &state)?;
        let label = format!("{} to be {state}", dump_compact(&target));
        let deadline = Instant::now() + timeout;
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
        self.outcome = Outcome::NotSent;
        if !ACTIONS.contains(&op) {
            return Err(PilotError::bad_request("Expected an input operation"));
        }
        let expectation = args.remove("expect").map(Expectation::parse).transpose()?;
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
        if args.contains_key("window") || args.contains_key("op") {
            return Err(PilotError::bad_request("Use select_window before acting"));
        }
        if args.contains_key("guard") {
            return Err(PilotError::bad_request("Guard is internal"));
        }
        let guard = json!({
            "surface": before["surface"],
            "token": raw_node["token"],
        });
        let mut payload = args;
        payload.insert("op".to_owned(), Value::String(op.to_owned()));
        // Reject malformed input before entering the uncertain dispatch phase.
        serde_json::from_value::<crate::protocol::Operation>(Value::Object(payload.clone()))
            .map_err(|e| PilotError::bad_request(e.to_string()))?;
        payload.insert("guard".to_owned(), guard);

        // Single write: never retry an action.
        self.outcome = Outcome::Unknown;
        let ack = self
            .call_ui(self.with_window(Value::Object(payload)))
            .inspect_err(|err| {
                if matches!(err.code, code::STALE_REF | code::BAD_REQUEST) {
                    self.outcome = Outcome::Rejected;
                }
            })?;
        if ack.get("dispatched").and_then(Value::as_bool) != Some(true) {
            return Err(PilotError::failed("Missing dispatch acknowledgement"));
        }
        self.outcome = Outcome::Dispatched;
        let prev_surface = before.get("surface").and_then(Value::as_u64).unwrap_or(0);
        let ack_frame = ack.get("frame").and_then(Value::as_u64).unwrap_or(0);
        let mut closed_window: Option<u64> = None;
        let pinned_before = self.selected_window;
        let post = self
            .observe(
                false,
                Some((prev_surface, ack_frame)),
                Duration::from_secs(5),
            )
            .and_then(|_| self.settle());
        if let Err(err) = post {
            if err.code == code::STALE_REF {
                if let Some(pinned) = pinned_before {
                    if self.selection_required && self.selected_window.is_none() {
                        closed_window = Some(pinned);
                        self.selection_required = false;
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
        // Acknowledgement and a stable frame do not prove the intended effect.
        // Only read again while checking the assertion, never resubmit the action.
        let verification = expectation
            .map(|condition| condition.verify(self))
            .transpose();
        if let Some(after) = &self.frame {
            self.last_diff = diff(&before, after);
        }

        let mut out = self.summary();
        out.insert(
            "dispatched".to_owned(),
            matched.get("id").cloned().unwrap_or(Value::Null),
        );
        if let Some(verified) = verification? {
            self.outcome = Outcome::Verified;
            out.insert("verified".to_owned(), verified);
        }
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
            return Ok(json!({ "matches": find(nodes, target)?, "revision": self.revision }));
        }
        if op == "diff" && args.is_empty() {
            return Ok(self.last_diff.clone());
        }
        if op == "snapshot" && !args.is_empty() {
            return self.next_snapshot(args);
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

        self.outcome = Outcome::NotSent;
        let step = self.trace.len() + 1;
        let start = Instant::now();
        // Only a new command may establish a new connection. Never replay
        // an interrupted action or collect its evidence from a new host.
        let outcome = self
            .ensure_connected()
            .and_then(|_| self.execute(&op, args.clone()));
        let mut result_map = match outcome {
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
                if !self.transport_broken()
                    && !self.selection_required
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

        if ACTIONS.contains(&op.as_str()) {
            result_map.insert("outcome".to_owned(), json!(self.outcome));
            if matches!(self.outcome, Outcome::Dispatched) && self.last_diff.get("state").is_some()
            {
                result_map.insert("diff".to_owned(), self.last_diff.clone());
            }
        }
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
            .filter(|s| matches!(s["outcome"].as_str(), Some("dispatched" | "verified")))
            .count();
        let checks: Vec<&Value> = self
            .trace
            .iter()
            .filter(|s| {
                s["op"] == "expect" || s["op"] == "wait_for" || s["args"].get("expect").is_some()
            })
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
            let outcome = s["outcome"]
                .as_str()
                .map(|outcome| format!("{outcome} · "))
                .unwrap_or_default();
            lines.push(format!("- {step} · `{op} {args}` · {outcome}{effect}"));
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
}

impl LazySession {
    pub fn new(socket: PathBuf, method: impl Into<String>, out_dir: PathBuf) -> Self {
        Self {
            socket,
            method: method.into(),
            out_dir,
            session: None,
        }
    }

    pub fn request(&mut self, command: Value) -> Value {
        if self.session.is_none() {
            let mut client = match SocketClient::connect(&self.socket, self.method.clone()) {
                Ok(c) => c,
                Err(err) => return Value::Object(error_map(&err)),
            };
            if let Err(err) = client.hello() {
                return Value::Object(error_map(&err));
            }
            self.session = match Session::new(client, self.out_dir.clone()) {
                Ok(session) => Some(session),
                Err(err) => return Value::Object(error_map(&err)),
            };
        }
        self.session.as_mut().unwrap().request(command)
    }
}

fn window_in_listing(listing: &Value, id: u64) -> bool {
    listing
        .get("windows")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|w| w.get("window").and_then(Value::as_u64) == Some(id))
        })
}
