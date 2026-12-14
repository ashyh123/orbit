//! DevTools event handling and per-tab live state tracking.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Condvar, Mutex, Weak},
    thread,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use gpui_cef::devtools::Event;
use orbit_agent_core::api_index::ApiIndex;
use serde_json::{json, Value};

use crate::{
    lock_mutex, network::mock_rule_matches, session::TabSession, MockRule, PendingFileChooser,
    ANSWER,
};

/// Maximum number of console or network log entries retained per tab.
pub(crate) const MAX_LOGS: usize = 200;
/// Maximum number of tracked inflight request metadata entries before pruning.
const MAX_INFLIGHT_META: usize = 500;

/// How long `Wait::NetworkIdle` requires zero inflight requests.
pub(crate) const NETWORK_IDLE_QUIET: Duration = Duration::from_millis(300);
/// A request answered this long ago counts as done for `Wait::NetworkIdle`,
/// even with no `loadingFinished`: Chromium sends none while the page leaves
/// a `fetch` body unread.
pub(crate) const NETWORK_IDLE_ANSWERED: Duration = Duration::from_millis(500);
/// A request still unanswered after this long when a wait starts is a
/// long-lived connection (long poll, stream) the wait does not hold for.
pub(crate) const NETWORK_IDLE_BACKGROUND: Duration = Duration::from_secs(1);

/// A request between `requestWillBeSent` and `loadingFinished`/`loadingFailed`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Inflight {
    pub(crate) since: Instant,
    pub(crate) answered: Option<Instant>,
}

impl Inflight {
    /// From when this request no longer holds up a network-idle wait that
    /// started at `wait_started`, or None while it still does at `now`.
    fn idle_from(&self, wait_started: Instant, now: Instant) -> Option<Instant> {
        match self.answered {
            Some(at) => Some(at + NETWORK_IDLE_ANSWERED).filter(|from| *from <= now),
            None => Some(self.since + NETWORK_IDLE_BACKGROUND).filter(|from| *from <= wait_started),
        }
    }
}

/// Metadata captured when `Network.requestWillBeSent` fires, merged into the
/// completed/failed entry when `Network.responseReceived` or `loadingFailed` arrives.
#[derive(Clone, Debug)]
pub(crate) struct InflightMeta {
    method: String,
    url: String,
    request_headers: Value,
    post_data: Option<String>,
    resource_type: Option<String>,
    timestamp: f64,
}

/// Metadata for an attached out-of-process iframe (OOPIF) child target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChildFrame {
    pub(crate) target_id: String,
    pub(crate) url: String,
    pub(crate) title: String,
}

/// Live state maintained per attached tab by its background event-pump thread.
pub(crate) struct TabState {
    pub(crate) dead: bool,
    pub(crate) loading: bool,
    pub(crate) nav_seq: u64,
    /// Bumped only by main-frame `Page.navigatedWithinDocument` (history
    /// API, hash changes, SPA back/forward): navigations that keep the
    /// loader id, so waiting for that to change would never end.
    pub(crate) same_document_seq: u64,
    pub(crate) load_seq: u64,
    pub(crate) loader_id: Option<String>,
    /// Id of the main frame, learned from `Page.getFrameTree` or a
    /// main-frame `Page.frameNavigated`.
    pub(crate) main_frame_id: Option<String>,
    /// URL of the main frame's latest committed navigation.
    pub(crate) main_url: Option<String>,
    /// Set when the main frame asked to navigate (form submit, script,
    /// link) and that navigation has not committed or stopped yet.
    pub(crate) pending_nav: Option<String>,
    pub(crate) inflight: HashMap<String, Inflight>,
    pub(crate) inflight_meta: HashMap<String, InflightMeta>,
    /// When the last tracked request finished or failed.
    pub(crate) last_request_done: Instant,
    pub(crate) console_logs: VecDeque<Value>,
    pub(crate) network_logs: VecDeque<Value>,
    pub(crate) api_index: ApiIndex,
    pub(crate) network_seq: u64,
    pub(crate) network_watchers: usize,
    pub(crate) pending_dialog: Option<Value>,
    pub(crate) file_chooser_count: u64,
    pub(crate) last_file_chooser: Option<PendingFileChooser>,
    pub(crate) child_frames: HashMap<String, ChildFrame>,
    pub(crate) mock_rules: Vec<MockRule>,
    /// `Network.setBlockedURLs` has a non-empty list in force.
    pub(crate) blocks_urls: bool,
    /// A raw `cdp` call changed session state Orbit does not track itself
    /// (see [`cdp_call_leaves_state`]). Never cleared: a guess either way.
    pub(crate) raw_state: bool,
}

impl TabState {
    /// From when the network has been quiet for a wait that started at
    /// `wait_started`, or None while a request still holds it up.
    pub(crate) fn network_idle_from(&self, wait_started: Instant) -> Option<Instant> {
        let now = Instant::now();
        let mut from = self.last_request_done;
        for req in self.inflight.values() {
            from = from.max(req.idle_from(wait_started, now)?);
        }
        Some(from)
    }

    pub(crate) fn new() -> Self {
        Self {
            dead: false,
            loading: false,
            nav_seq: 0,
            same_document_seq: 0,
            load_seq: 0,
            loader_id: None,
            main_frame_id: None,
            main_url: None,
            pending_nav: None,
            inflight: HashMap::new(),
            inflight_meta: HashMap::new(),
            last_request_done: Instant::now(),
            console_logs: VecDeque::with_capacity(MAX_LOGS),
            network_logs: VecDeque::with_capacity(MAX_LOGS),
            api_index: ApiIndex::new(),
            network_seq: 0,
            network_watchers: 0,
            pending_dialog: None,
            file_chooser_count: 0,
            last_file_chooser: None,
            child_frames: HashMap::new(),
            mock_rules: Vec::new(),
            blocks_urls: false,
            raw_state: false,
        }
    }

    /// Whether `frame_id` names the main frame. Unknown main frame ids count
    /// as not main, so subframe activity never reads as the page moving.
    fn is_main_frame(&self, frame_id: Option<&str>) -> bool {
        matches!((frame_id, self.main_frame_id.as_deref()), (Some(f), Some(m)) if f == m)
    }

    /// A frame known not to be the main one.
    fn is_other_frame(&self, frame_id: Option<&str>) -> bool {
        matches!((frame_id, self.main_frame_id.as_deref()), (Some(f), Some(m)) if f != m)
    }

    /// Records that the main frame started a navigation that has not
    /// committed yet. Bumps `nav_seq` so `settle_after_action` notices it even
    /// before `Page.frameStartedLoading` arrives (form submissions and script
    /// navigations start a task later than the click that caused them).
    pub(crate) fn note_requested_navigation(&mut self, url: &str) {
        self.nav_seq = self.nav_seq.wrapping_add(1);
        self.pending_nav = Some(url.to_string());
    }

    /// Whether this session holds something a reload of its page would lose:
    /// interception or blocking rules the agent set, a file chooser or dialog
    /// waiting on it, or state set through raw `cdp`.
    pub(crate) fn has_live_state(&self) -> bool {
        !self.mock_rules.is_empty()
            || self.blocks_urls
            || self.raw_state
            || self.last_file_chooser.is_some()
            || self.pending_dialog.is_some()
    }

    /// Fills in what a session attached mid-load missed. Events from before
    /// `Page.enable` are never replayed: a page that committed its main-frame
    /// `Page.frameNavigated` before then never gets a `main_url`, so it never
    /// reads as arrived and `open` waits out its whole `LOAD` timeout.
    ///
    /// `frame` is `Page.getFrameTree`'s main frame and `ready_state` the
    /// page's `document.readyState`, both read after `Page.enable`;
    /// `load_seq_before` is `load_seq` from before they were read. What an
    /// event already set wins, since events are at least as new. Returns
    /// `true` if waiters should be notified.
    pub(crate) fn seed_from_page(
        &mut self,
        frame: &Value,
        ready_state: Option<&str>,
        load_seq_before: u64,
    ) -> bool {
        let mut changed = false;
        if self.main_frame_id.is_none() {
            if let Some(id) = frame.get("id").and_then(Value::as_str) {
                self.main_frame_id = Some(id.to_string());
                changed = true;
            }
        }
        if self.loader_id.is_none() {
            if let Some(loader) = frame.get("loaderId").and_then(Value::as_str) {
                self.loader_id = Some(loader.to_string());
                changed = true;
            }
        }
        if self.main_url.is_none() {
            if let Some(url) = frame.get("url").and_then(Value::as_str) {
                let fragment = frame
                    .get("urlFragment")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                self.main_url = Some(format!("{url}{fragment}"));
                changed = true;
            }
        }
        // Still loading, and no load event since the read: the
        // `Page.frameStartedLoading` was missed too. Once the page is known,
        // `loading` false would read as arrived before it loaded.
        if ready_state.is_some_and(|s| s != "complete")
            && !self.loading
            && self.load_seq == load_seq_before
        {
            self.loading = true;
            changed = true;
        }
        changed
    }

    /// Updates tab state from one DevTools event. Returns `true` if waiters on
    /// the condition variable should be notified.
    pub(crate) fn apply_event(&mut self, event: &Event) -> bool {
        match event.method.as_str() {
            "Page.frameStartedLoading" | "Page.frameStoppedLoading"
                if self.is_other_frame(event.params.get("frameId").and_then(Value::as_str)) =>
            {
                // An iframe starting or stopping says nothing of the page's load.
                false
            }
            "Page.frameStartedLoading" => {
                self.loading = true;
                true
            }
            "Page.frameStoppedLoading" | "Page.loadEventFired" => {
                self.loading = false;
                self.load_seq = self.load_seq.wrapping_add(1);
                // A requested navigation that never commits (204, download,
                // cancelled) ends with the main frame stopping.
                let frame_id = event.params.get("frameId").and_then(Value::as_str);
                if event.method == "Page.loadEventFired" || self.is_main_frame(frame_id) {
                    self.pending_nav = None;
                }
                true
            }
            "Page.frameRequestedNavigation" => {
                let frame_id = event.params.get("frameId").and_then(Value::as_str);
                let disposition = event.params.get("disposition").and_then(Value::as_str);
                let here = disposition.is_none_or(|d| d == "currentTab");
                if here && self.is_main_frame(frame_id) {
                    let url = event.params["url"].as_str().unwrap_or_default();
                    self.note_requested_navigation(url);
                    true
                } else {
                    false
                }
            }
            "Page.frameNavigated" => {
                let frame = &event.params["frame"];
                let is_main = frame.get("parentId").and_then(Value::as_str).is_none();
                if is_main {
                    self.nav_seq = self.nav_seq.wrapping_add(1);
                    self.last_file_chooser = None;
                    self.pending_nav = None;
                    if let Some(loader) = frame.get("loaderId").and_then(Value::as_str) {
                        self.loader_id = Some(loader.to_string());
                    }
                    if let Some(id) = frame.get("id").and_then(Value::as_str) {
                        self.main_frame_id = Some(id.to_string());
                    }
                    if let Some(url) = frame.get("url").and_then(Value::as_str) {
                        let fragment = frame
                            .get("urlFragment")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        self.main_url = Some(format!("{url}{fragment}"));
                    }
                    true
                } else {
                    false
                }
            }
            "Page.navigatedWithinDocument" => {
                self.nav_seq = self.nav_seq.wrapping_add(1);
                let frame_id = event.params.get("frameId").and_then(Value::as_str);
                if self.is_main_frame(frame_id) {
                    self.same_document_seq = self.same_document_seq.wrapping_add(1);
                    self.pending_nav = None;
                    if let Some(url) = event.params.get("url").and_then(Value::as_str) {
                        self.main_url = Some(url.to_string());
                    }
                }
                true
            }
            "Network.requestWillBeSent" => {
                // A main-frame document request with a new loader is a
                // navigation starting (covers POST form submissions).
                let params = &event.params;
                if params.get("type").and_then(Value::as_str) == Some("Document")
                    && self.is_main_frame(params.get("frameId").and_then(Value::as_str))
                    && params
                        .get("loaderId")
                        .and_then(Value::as_str)
                        .is_some_and(|l| self.loader_id.as_deref() != Some(l))
                {
                    let url = params["request"]["url"].as_str().unwrap_or_default();
                    let url = url.to_string();
                    self.note_requested_navigation(&url);
                }
                if let Some(req_id) = event.params["requestId"].as_str() {
                    let req = &event.params["request"];
                    let url = req["url"].as_str().unwrap_or_default();
                    let method = req["method"].as_str().unwrap_or("GET");
                    let request_headers = req
                        .get("headers")
                        .filter(|v| v.is_object())
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let post_data = req
                        .get("postData")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let resource_type = event
                        .params
                        .get("type")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let timestamp = event
                        .params
                        .get("wallTime")
                        .and_then(Value::as_f64)
                        .or_else(|| event.params.get("timestamp").and_then(Value::as_f64))
                        .unwrap_or(0.0);
                    if !url.ends_with("/favicon.ico") {
                        // A redirect reuses the id: the request is still going.
                        let entry = self.inflight.entry(req_id.to_string()).or_insert(Inflight {
                            since: Instant::now(),
                            answered: None,
                        });
                        entry.answered = None;
                    }
                    if self.inflight_meta.len() >= MAX_INFLIGHT_META {
                        self.inflight_meta.clear();
                    }
                    self.inflight_meta.insert(
                        req_id.to_string(),
                        InflightMeta {
                            method: method.to_string(),
                            url: url.to_string(),
                            request_headers,
                            post_data,
                            resource_type,
                            timestamp,
                        },
                    );
                    return true;
                }
                false
            }
            "Network.responseReceived" => {
                if let Some(req_id) = event.params["requestId"].as_str() {
                    if let Some(req) = self.inflight.get_mut(req_id) {
                        req.answered = Some(Instant::now());
                    }
                    let resp = &event.params["response"];
                    let meta = self.inflight_meta.get(req_id).cloned();
                    let method = meta
                        .as_ref()
                        .map(|m| m.method.clone())
                        .unwrap_or_else(|| "GET".to_string());
                    let meta_url = meta.as_ref().map(|m| m.url.clone()).unwrap_or_default();
                    let url = resp["url"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or(meta_url);
                    let status = resp.get("status").cloned().unwrap_or(Value::Null);
                    let mime = resp.get("mimeType").cloned().unwrap_or(Value::Null);
                    let request_headers = meta
                        .as_ref()
                        .map(|m| m.request_headers.clone())
                        .unwrap_or_else(|| json!({}));
                    let post_data_str = meta.as_ref().and_then(|m| m.post_data.clone());
                    let post_data = post_data_str
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    let response_headers = resp
                        .get("headers")
                        .filter(|v| v.is_object())
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let resource_type_str = event
                        .params
                        .get("type")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| meta.as_ref().and_then(|m| m.resource_type.clone()));
                    let resource_type = resource_type_str
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    let timestamp = meta
                        .as_ref()
                        .map(|m| m.timestamp)
                        .filter(|t| *t > 0.0)
                        .or_else(|| event.params.get("timestamp").and_then(Value::as_f64))
                        .unwrap_or(0.0);
                    self.api_index.record(
                        &method,
                        &url,
                        status.as_u64(),
                        mime.as_str().unwrap_or(""),
                        resource_type_str.as_deref(),
                        &request_headers,
                        post_data_str.as_deref(),
                    );
                    self.network_seq = self.network_seq.wrapping_add(1);
                    push_capped(
                        &mut self.network_logs,
                        json!({
                            "request_id": req_id,
                            "url": url,
                            "method": method,
                            "status": status,
                            "mime": mime,
                            "error": Value::Null,
                            "request_headers": request_headers,
                            "post_data": post_data,
                            "response_headers": response_headers,
                            "resource_type": resource_type,
                            "timestamp": timestamp,
                        }),
                    );
                    return self.network_watchers > 0;
                }
                false
            }
            "Network.loadingFinished" => {
                if let Some(req_id) = event.params["requestId"].as_str() {
                    if self.inflight.remove(req_id).is_some() {
                        self.last_request_done = Instant::now();
                    }
                    self.inflight_meta.remove(req_id);
                    return true;
                }
                false
            }
            "Network.loadingFailed" => {
                if let Some(req_id) = event.params["requestId"].as_str() {
                    if self.inflight.remove(req_id).is_some() {
                        self.last_request_done = Instant::now();
                    }
                    let meta = self.inflight_meta.remove(req_id);
                    let method = meta
                        .as_ref()
                        .map(|m| m.method.clone())
                        .unwrap_or_else(|| "GET".to_string());
                    let url = meta.as_ref().map(|m| m.url.clone()).unwrap_or_default();
                    let request_headers = meta
                        .as_ref()
                        .map(|m| m.request_headers.clone())
                        .unwrap_or_else(|| json!({}));
                    let post_data = meta
                        .as_ref()
                        .and_then(|m| m.post_data.clone())
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    let resource_type = event
                        .params
                        .get("type")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| meta.as_ref().and_then(|m| m.resource_type.clone()))
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    let timestamp = meta
                        .as_ref()
                        .map(|m| m.timestamp)
                        .filter(|t| *t > 0.0)
                        .or_else(|| event.params.get("timestamp").and_then(Value::as_f64))
                        .unwrap_or(0.0);
                    let error = event.params["errorText"]
                        .as_str()
                        .unwrap_or("request failed");
                    push_capped(
                        &mut self.network_logs,
                        json!({
                            "request_id": req_id,
                            "url": url,
                            "method": method,
                            "status": Value::Null,
                            "mime": Value::Null,
                            "error": error,
                            "request_headers": request_headers,
                            "post_data": post_data,
                            "response_headers": json!({}),
                            "resource_type": resource_type,
                            "timestamp": timestamp,
                        }),
                    );
                    return true;
                }
                false
            }
            "Runtime.consoleAPICalled" => {
                let kind = event.params["type"].as_str().unwrap_or("log");
                let text = format_console_args(event.params["args"].as_array());
                let timestamp = event.params["timestamp"].as_f64().unwrap_or(0.0);
                push_capped(
                    &mut self.console_logs,
                    json!({
                        "type": kind,
                        "text": text,
                        "timestamp": timestamp,
                    }),
                );
                false
            }
            "Page.javascriptDialogOpening" => {
                self.pending_dialog = Some(json!({
                    "type": event.params["type"],
                    "message": event.params["message"],
                    "default_prompt": event.params["defaultPrompt"],
                }));
                true
            }
            "Page.javascriptDialogClosed" => {
                self.pending_dialog = None;
                true
            }
            "Page.fileChooserOpened" => {
                self.file_chooser_count = self.file_chooser_count.wrapping_add(1);
                self.last_file_chooser = Some(PendingFileChooser {
                    backend_node_id: event.params["backendNodeId"].as_i64(),
                    mode: event.params["mode"]
                        .as_str()
                        .unwrap_or("selectSingle")
                        .to_string(),
                });
                true
            }
            "Target.attachedToTarget" => {
                if let Some(session_id) = event.params["sessionId"].as_str() {
                    let info = &event.params["targetInfo"];
                    if info["type"].as_str() == Some("iframe") {
                        let target_id = info["targetId"].as_str().unwrap_or_default().to_string();
                        let url = info["url"].as_str().unwrap_or_default().to_string();
                        let title = info["title"].as_str().unwrap_or_default().to_string();
                        self.child_frames.insert(
                            session_id.to_string(),
                            ChildFrame {
                                target_id,
                                url,
                                title,
                            },
                        );
                        return true;
                    }
                }
                false
            }
            "Target.detachedFromTarget" => {
                if let Some(session_id) = event.params["sessionId"].as_str() {
                    if self.child_frames.remove(session_id).is_some() {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    pub(crate) fn resolve_oopif_session(&self, frame_id: &str, frame_url: &str) -> Option<String> {
        if frame_id.is_empty() || frame_id == "main" {
            return None;
        }
        if self.child_frames.contains_key(frame_id) {
            return Some(frame_id.to_string());
        }
        if let Some((sid, _)) = self
            .child_frames
            .iter()
            .find(|(_, cf)| !cf.target_id.is_empty() && cf.target_id == frame_id)
        {
            return Some(sid.clone());
        }
        if !frame_url.is_empty() {
            if let Some((sid, _)) = self.child_frames.iter().find(|(_, cf)| cf.url == frame_url) {
                return Some(sid.clone());
            }
            fn norm(u: &str) -> &str {
                u.split('#').next().unwrap_or(u).trim_end_matches('/')
            }
            let target_norm = norm(frame_url);
            if !target_norm.is_empty() {
                if let Some((sid, _)) = self
                    .child_frames
                    .iter()
                    .find(|(_, cf)| !cf.url.is_empty() && norm(&cf.url) == target_norm)
                {
                    return Some(sid.clone());
                }
            }
        }
        None
    }
}

fn push_capped(buf: &mut VecDeque<Value>, item: Value) {
    if buf.len() >= MAX_LOGS {
        buf.pop_front();
    }
    buf.push_back(item);
}

fn format_console_args(args: Option<&Vec<Value>>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    args.iter()
        .map(|arg| {
            if let Some(val) = arg.get("value") {
                match val {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                }
            } else if let Some(desc) = arg.get("description").and_then(Value::as_str) {
                desc.to_string()
            } else if let Some(unser) = arg.get("unserializableValue").and_then(Value::as_str) {
                unser.to_string()
            } else {
                arg.get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("undefined")
                    .to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn handle_fetch_request_paused(
    event: &Event,
    pump_tab: &Weak<TabSession>,
    pump_state: &Arc<(Mutex<TabState>, Condvar)>,
) {
    let (Some(req_id), Some(tab)) = (event.params["requestId"].as_str(), pump_tab.upgrade()) else {
        return;
    };
    let req_id = req_id.to_string();
    let url = event.params["request"]["url"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let matched_rule = {
        let st = pump_state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.mock_rules
            .iter()
            .find(|rule| mock_rule_matches(&rule.url_pattern, &url))
            .cloned()
    };
    let _ = thread::spawn(move || {
        if let Some(rule) = matched_rule {
            let response_headers: Vec<Value> = rule
                .headers
                .iter()
                .map(|(k, v)| json!({ "name": k, "value": v }))
                .collect();
            let body_b64 = BASE64.encode(rule.body.as_bytes());
            let _ = tab.call_on(
                None,
                "Fetch.fulfillRequest",
                json!({
                    "requestId": req_id,
                    "responseCode": rule.status,
                    "responseHeaders": response_headers,
                    "body": body_b64,
                }),
                Duration::from_secs(5),
            );
        } else {
            let _ = tab.call_on(
                None,
                "Fetch.continueRequest",
                json!({ "requestId": req_id }),
                Duration::from_secs(5),
            );
        }
    });
}

pub(crate) fn dispatch_devtools_event(
    event: &Event,
    pump_tab: &Weak<TabSession>,
    pump_state: &Arc<(Mutex<TabState>, Condvar)>,
) {
    if event.method == "Target.attachedToTarget"
        && event.params["waitingForDebugger"].as_bool() == Some(true)
    {
        if let (Some(cid), Some(tab)) = (event.params["sessionId"].as_str(), pump_tab.upgrade()) {
            let _ = tab.call_on(
                Some(cid),
                "Runtime.runIfWaitingForDebugger",
                json!({}),
                Duration::from_secs(2),
            );
        }
    } else if event.method == "Fetch.requestPaused" {
        handle_fetch_request_paused(event, pump_tab, pump_state);
    }
    let should_notify = {
        let mut st = pump_state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.apply_event(event)
    };
    if should_notify {
        pump_state.1.notify_all();
    }
}

/// Reads the main frame and its readiness into a newly attached session's
/// state (see [`TabState::seed_from_page`]). Failures leave the state to
/// events alone, as before.
pub(crate) fn seed_frame_state(session: &TabSession) {
    let load_seq_before = lock_mutex(&session.state.0).load_seq;
    let Ok(tree) = session.call_on(None, "Page.getFrameTree", json!({}), ANSWER) else {
        return;
    };
    let ready = session
        .call_on(
            None,
            "Runtime.evaluate",
            json!({ "expression": "document.readyState", "returnByValue": true }),
            ANSWER,
        )
        .ok();
    let ready_state = ready.as_ref().and_then(|v| v["result"]["value"].as_str());
    let (lock, cvar) = &*session.state;
    let mut st = lock_mutex(lock);
    if st.seed_from_page(&tree["frameTree"]["frame"], ready_state, load_seq_before) {
        cvar.notify_all();
    }
}

pub(crate) fn is_arrived(st: &TabState) -> bool {
    !st.loading
        && st
            .main_url
            .as_deref()
            .is_some_and(|u| !u.is_empty() && u != "about:blank")
}
