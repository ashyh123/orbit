//! Reading a page and acting in it for an agent, over the DevTools pipe.
//!
//! Everything here blocks until Chromium answers, so it runs off the main
//! thread. DevTools sessions are pooled per target in [`SESSIONS`] and kept
//! alive with a lightweight background event-pump thread so domain setup,
//! navigation tracking, network/console capture, and dialog interception happen
//! once per tab instead of per call.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Condvar, Mutex, OnceLock, Weak,
    },
    thread,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use gpui_cef::devtools::{DevToolsFfi, Event, Session};
use serde_json::{json, Value};

use super::scroll_settle::{self, ScrollAxis, ScrollReport, ScrollWatch};
use super::snapshot::{self, Options, Scope, Snapshot, ViewportInfo};

/// How long one DevTools command gets by default.
const ANSWER: Duration = Duration::from_secs(10);
/// The DevTools object group holding a watched scroll chain.
const SCROLL_WATCH_GROUP: &str = "orbit-scroll-watch";
/// How long one sample of a watched scroll may take.
const SCROLL_SAMPLE_TIMEOUT: Duration = Duration::from_millis(250);
/// Collects the elements under `(x, y)` (through open shadow roots and slots)
/// up to the document, then the window. Marks the chain `blind` when the
/// point is over a frame whose scrolling it cannot see.
const SCROLL_CHAIN_JS: &str = r#"(x, y) => {
    let el = document.elementFromPoint(x, y);
    for (let i = 0; el && el.shadowRoot && i < 32; i++) {
        const inner = el.shadowRoot.elementFromPoint(x, y);
        if (!inner || inner === el) break;
        el = inner;
    }
    if (el && /^(IFRAME|FRAME|EMBED|OBJECT)$/.test(el.nodeName)) {
        throw new Error('blind: the wheel is over a frame');
    }
    const chain = [];
    for (let n = el, i = 0; n && i < 512; i++) {
        if (n.nodeType === 1) chain.push(n);
        const parent = n.assignedSlot || n.parentNode;
        n = parent && parent.nodeType === 11 ? parent.host : parent;
    }
    chain.push(window);
    return chain;
}"#;
/// Reads the offsets of a chain from `SCROLL_CHAIN_JS` as
/// `[x0, y0, x1, y1, ...]`.
const SCROLL_SAMPLE_JS: &str = r#"function () {
    const out = [];
    for (let i = 0; i < this.length; i++) {
        const n = this[i];
        if (n === window) out.push(window.scrollX || 0, window.scrollY || 0);
        else out.push(n.scrollLeft || 0, n.scrollTop || 0);
    }
    return out;
}"#;
/// The most text `read` gives back, in characters.
const MAX_READ: usize = 60_000;

/// The page's text for `read`, with the text of same-origin frames after it
/// (a frame's content is not in its parent's innerText), each headed with
/// the frame's title or address.
const READ_PAGE_JS: &str = "(() => { \
  const frames = []; \
  const walk = (doc, depth) => { \
    const list = [...doc.getElementsByTagName('iframe'), ...doc.getElementsByTagName('frame')]; \
    for (const f of list) { \
      let d = null; try { d = f.contentDocument; } catch (e) {} \
      if (!d || !d.body) continue; \
      const t = (d.body.innerText || '').trim(); \
      if (t) frames.push('[frame: ' + (f.title || f.src || '') + ']\\n' + t); \
      if (depth < 3) walk(d, depth + 1); \
    } \
  }; \
  try { walk(document, 0); } catch (e) {} \
  const main = document.body ? document.body.innerText : ''; \
  return { title: document.title, url: location.href, \
           text: frames.length ? main + '\\n\\n' + frames.join('\\n\\n') : main }; \
})()";

fn format_read_output(page: &Value) -> String {
    let text = page["text"].as_str().unwrap_or_default().trim();
    let mut shown: String = text.chars().take(MAX_READ).collect();
    if shown.len() < text.len() {
        shown.push_str("\n… (the page goes on; this is the first part of it)");
    }
    format!(
        "{}\n{}\n\n{}",
        page["title"].as_str().unwrap_or_default(),
        page["url"].as_str().unwrap_or_default(),
        shown
    )
}
/// Maximum number of console or network log entries retained per tab.
const MAX_LOGS: usize = 200;
/// Maximum number of tracked inflight request metadata entries before pruning.
const MAX_INFLIGHT_META: usize = 500;
/// How long `settle_after_action` waits to see if an action triggered navigation.
const SETTLE_DETECT: Duration = Duration::from_millis(15);
/// How long to wait for the page to say whether a click navigated it.
const CLICK_EFFECTS: Duration = Duration::from_millis(250);
/// How long `settle_after_action` waits for a requested main-frame navigation
/// (form submit, script) to start loading before giving up on it.
const PENDING_NAV_GRACE: Duration = Duration::from_secs(1);
/// How long `Wait::NetworkIdle` requires zero inflight requests.
const NETWORK_IDLE_QUIET: Duration = Duration::from_millis(300);
/// A request answered this long ago counts as done for `Wait::NetworkIdle`,
/// even with no `loadingFinished`: Chromium sends none while the page leaves
/// a `fetch` body unread.
const NETWORK_IDLE_ANSWERED: Duration = Duration::from_millis(500);
/// A request still unanswered after this long when a wait starts is a
/// long-lived connection (long poll, stream) the wait does not hold for.
const NETWORK_IDLE_BACKGROUND: Duration = Duration::from_secs(1);

/// A request between `requestWillBeSent` and `loadingFinished`/`loadingFailed`.
#[derive(Clone, Copy, Debug)]
struct Inflight {
    since: Instant,
    answered: Option<Instant>,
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

/// Why something did not happen, in a way an agent can act on.
#[derive(Debug, PartialEq)]
pub enum Trouble {
    /// The element is under something else, described here.
    Covered(String),
    /// The element is no longer in the page.
    Gone,
    /// Anything else.
    Failed(String),
}

impl From<String> for Trouble {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// Result of a scoped snapshot, including page metadata and any open JS dialog.
#[derive(Debug, Clone)]
pub struct SnapshotResult {
    pub document: String,
    pub title: String,
    pub url: String,
    pub snapshot: Snapshot,
    pub dialog: Option<Value>,
    pub next_ref: usize,
}

/// Options for [`Page::screenshot_with_session`].
#[derive(Debug, Clone)]
pub struct ScreenshotOptions {
    pub format: String,
    pub quality: u8,
    pub scale_css: bool,
    pub full_page: bool,
    pub path: Option<String>,
}

impl Default for ScreenshotOptions {
    fn default() -> Self {
        Self {
            format: "jpeg".to_string(),
            quality: 80,
            scale_css: true,
            full_page: false,
            path: None,
        }
    }
}

/// Output of [`Page::screenshot_with_session`].
#[derive(Debug, Clone)]
pub struct ScreenshotOutput {
    pub data: Option<String>,
    pub mime: String,
    pub path: Option<String>,
    pub bytes: usize,
}

/// Metadata for an intercepted native file chooser dialog (`Page.fileChooserOpened`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFileChooser {
    pub backend_node_id: Option<i64>,
    pub mode: String,
}

/// Rule for intercepting and fulfilling matching HTTP requests via CDP `Fetch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockRule {
    pub url_pattern: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// Metadata captured when `Network.requestWillBeSent` fires, merged into the
/// completed/failed entry when `Network.responseReceived` or `loadingFailed` arrives.
#[derive(Clone, Debug)]
struct InflightMeta {
    method: String,
    url: String,
    request_headers: Value,
    post_data: Option<String>,
    resource_type: Option<String>,
    timestamp: f64,
}

/// Metadata for an attached out-of-process iframe (OOPIF) child target.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChildFrame {
    target_id: String,
    url: String,
    title: String,
}

/// Live state maintained per attached tab by its background event-pump thread.
struct TabState {
    dead: bool,
    loading: bool,
    nav_seq: u64,
    /// Bumped only by main-frame `Page.navigatedWithinDocument` (history
    /// API, hash changes, SPA back/forward): navigations that keep the
    /// loader id, so waiting for that to change would never end.
    same_document_seq: u64,
    load_seq: u64,
    loader_id: Option<String>,
    /// Id of the main frame, learned from `Page.getFrameTree` or a
    /// main-frame `Page.frameNavigated`.
    main_frame_id: Option<String>,
    /// URL of the main frame's latest committed navigation.
    main_url: Option<String>,
    /// Set when the main frame asked to navigate (form submit, script,
    /// link) and that navigation has not committed or stopped yet.
    pending_nav: Option<String>,
    inflight: HashMap<String, Inflight>,
    inflight_meta: HashMap<String, InflightMeta>,
    /// When the last tracked request finished or failed.
    last_request_done: Instant,
    console_logs: VecDeque<Value>,
    network_logs: VecDeque<Value>,
    api_index: super::api_index::ApiIndex,
    network_seq: u64,
    network_watchers: usize,
    pending_dialog: Option<Value>,
    file_chooser_count: u64,
    last_file_chooser: Option<PendingFileChooser>,
    child_frames: HashMap<String, ChildFrame>,
    mock_rules: Vec<MockRule>,
    /// `Network.setBlockedURLs` has a non-empty list in force.
    blocks_urls: bool,
    /// A raw `cdp` call changed session state Orbit does not track itself
    /// (see [`cdp_call_leaves_state`]). Never cleared: a guess either way.
    raw_state: bool,
}

impl TabState {
    /// From when the network has been quiet for a wait that started at
    /// `wait_started`, or None while a request still holds it up.
    fn network_idle_from(&self, wait_started: Instant) -> Option<Instant> {
        let now = Instant::now();
        let mut from = self.last_request_done;
        for req in self.inflight.values() {
            from = from.max(req.idle_from(wait_started, now)?);
        }
        Some(from)
    }

    fn new() -> Self {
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
            api_index: super::api_index::ApiIndex::new(),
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
    fn note_requested_navigation(&mut self, url: &str) {
        self.nav_seq = self.nav_seq.wrapping_add(1);
        self.pending_nav = Some(url.to_string());
    }

    /// Whether this session holds something a reload of its page would lose:
    /// interception or blocking rules the agent set, a file chooser or dialog
    /// waiting on it, or state set through raw `cdp`.
    fn has_live_state(&self) -> bool {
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
    fn seed_from_page(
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
    fn apply_event(&mut self, event: &Event) -> bool {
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

    fn resolve_oopif_session(&self, frame_id: &str, frame_url: &str) -> Option<String> {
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

enum Transport {
    Ffi(Arc<DevToolsFfi>),
    Pipe(Session),
}

struct TabSession {
    id: u64,
    transport: Transport,
    state: Arc<(Mutex<TabState>, Condvar)>,
}

impl TabSession {
    fn is_dead(&self) -> bool {
        let state_dead = self
            .state
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .dead;
        if state_dead {
            return true;
        }
        match &self.transport {
            Transport::Ffi(ffi) => !ffi.is_alive(),
            Transport::Pipe(_) => false,
        }
    }

    fn is_pipe(&self) -> bool {
        matches!(self.transport, Transport::Pipe(_))
    }

    fn call_on(
        &self,
        child_session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        match &self.transport {
            Transport::Ffi(ffi) => ffi.call(child_session, method, params, timeout),
            Transport::Pipe(session) => match child_session {
                Some(cid) => gpui_cef::devtools::call_session(cid, method, params, timeout),
                None => session.call(method, params, timeout),
            },
        }
    }

    fn mark_dead(&self) {
        let mut st = self
            .state
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.dead = true;
        st.loading = false;
        self.state.1.notify_all();
    }

    /// Dispatches a batch of CDP commands in one pipeline and waits for all
    /// replies, returning `Ok(Vec::new())` immediately if a JS modal dialog
    /// opens so the caller can surface `receipt.dialog` without timing out.
    fn call_pipeline_dialog_aware(
        &self,
        child_session: Option<&str>,
        commands: &[(&str, Value)],
        timeout: Duration,
    ) -> Result<Vec<Value>, String> {
        match &self.transport {
            Transport::Ffi(ffi) => {
                let wake: gpui_cef::devtools::WakeCallback = {
                    let state = self.state.clone();
                    Arc::new(move || state.1.notify_all())
                };
                let mut pending = ffi.start_pipeline(child_session, commands, Some(wake))?;
                let deadline = Instant::now() + timeout;
                let (lock, cvar) = &*self.state;
                let mut st = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                loop {
                    if let Some(res) = pending.try_poll() {
                        return res;
                    }
                    if st.pending_dialog.is_some() {
                        return Ok(Vec::new());
                    }
                    if st.dead {
                        return Err("The tab closed.".into());
                    }
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        return Err("CDP input pipeline timed out".into());
                    };
                    if rem.is_zero() {
                        return Err("CDP input pipeline timed out".into());
                    }
                    let (guard, _) = cvar
                        .wait_timeout(st, rem.min(Duration::from_millis(50)))
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    st = guard;
                }
            }
            Transport::Pipe(_) => {
                let mut results = Vec::with_capacity(commands.len());
                for (method, params) in commands {
                    {
                        let st = self
                            .state
                            .0
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if st.pending_dialog.is_some() {
                            return Ok(Vec::new());
                        }
                        if st.dead {
                            return Err("The tab closed.".into());
                        }
                    }
                    let val = self.call_on(child_session, method, params.clone(), timeout)?;
                    results.push(val);
                    {
                        let st = self
                            .state
                            .0
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if st.pending_dialog.is_some() {
                            return Ok(Vec::new());
                        }
                        if st.dead {
                            return Err("The tab closed.".into());
                        }
                    }
                }
                Ok(results)
            }
        }
    }
}

/// Process-wide pool of persistent per-target DevTools sessions.
static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<TabSession>>>> = OnceLock::new();
/// Per-target single-flight locks serializing initial `attach_with_ffi` calls so
/// concurrent callers cannot spawn duplicate `devtools-events-*` threads.
static ATTACH_LOCKS: OnceLock<Mutex<HashMap<String, Weak<Mutex<()>>>>> = OnceLock::new();
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_UPLOAD_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Maximum number of CDP child iframes traversed per snapshot.
const MAX_CDP_IFRAMES: usize = 32;
/// Maximum nesting depth when traversing `Page.getFrameTree` child frames.
const MAX_CDP_IFRAME_DEPTH: usize = 16;

fn sessions_pool() -> &'static Mutex<HashMap<String, Arc<TabSession>>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn attach_locks_pool() -> &'static Mutex<HashMap<String, Weak<Mutex<()>>>> {
    ATTACH_LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn attach_lock_for(target: &str) -> Arc<Mutex<()>> {
    let mut locks = attach_locks_pool()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    locks.retain(|_, weak| weak.strong_count() > 0);
    if let Some(lock) = locks.get(target).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(target.to_string(), Arc::downgrade(&lock));
    lock
}

fn try_get_live_session(target: &str, has_live_ffi: bool) -> Option<Arc<TabSession>> {
    let pool = sessions_pool()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let existing = pool.get(target)?;
    let should_upgrade = has_live_ffi && existing.is_pipe();
    if !existing.is_dead() && !should_upgrade {
        Some(Arc::clone(existing))
    } else {
        None
    }
}

fn evict_if_same(target: &str, session_id: u64) {
    let mut pool = sessions_pool()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if pool
        .get(target)
        .is_some_and(|existing| existing.id == session_id)
    {
        pool.remove(target);
    }
}

/// Dispatch mode for input actions (`click`, `type`, `batch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMode {
    /// Fast renderer-direct form input with browser-trusted clicks.
    #[default]
    Auto,
    /// Native browser input (`aim`/`focus_clear` + CDP/trusted events).
    Trusted,
    /// Renderer-direct execution for both typing and left clicks.
    Fast,
}

/// Outcome of typing into an optional target node: where `type` aimed, the
/// URL the page went to when submitted, and the field's value read back after
/// typing (when there was a text field to read and no Enter press).
pub type TypeOutcome = (
    Option<(f64, f64)>,
    Option<String>,
    Option<super::replies::FieldReadback>,
);

/// Reads a `{kind, type, value}` field readback, from the renderer or from a
/// DevTools call.
fn field_readback(answer: &Value) -> Option<super::replies::FieldReadback> {
    super::replies::FieldReadback::from_parts(
        answer["kind"].as_str()?,
        answer["type"].as_str().unwrap_or_default(),
        answer["value"].as_str().unwrap_or_default(),
    )
}

/// Input request descriptor for [`Page::fetch_all`].
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub url: String,
    pub method: String,
    pub headers: Value,
    pub body: Option<String>,
}

/// Condition descriptor for [`Page::wait_watch`].
#[derive(Debug, Clone)]
pub struct WatchCondition {
    pub kind: String,
    pub value: String,
    pub state: Option<String>,
    pub attribute: Option<String>,
    pub expected: Option<String>,
}

/// Matched condition result returned by [`Page::wait_watch`].
#[derive(Debug, Clone)]
pub struct WatchHit {
    pub matched_index: usize,
    pub kind: String,
    pub value: String,
    pub detail: Value,
}

/// A handle to a pooled DevTools session for one page target.
pub struct Page {
    target: String,
    session: Arc<TabSession>,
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

fn dispatch_devtools_event(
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

fn renderer_call(
    bridge: &gpui_cef::RendererBridge,
    frame_id: &str,
    op: &str,
    params: &Value,
    timeout: Duration,
) -> Result<(gpui_cef::FramePayload, Value), Trouble> {
    let payload = bridge
        .request_frame(frame_id, op, &params.to_string(), timeout)
        .map_err(Trouble::Failed)?;
    let resp = parse_renderer_json(&payload.bytes)?;
    if resp["ok"].as_bool() != Some(true) {
        return Err(renderer_trouble(&resp, &format!("renderer {op} failed")));
    }
    Ok((payload, resp))
}

fn renderer_aim_xy(
    bridge: &gpui_cef::RendererBridge,
    frame_id: &str,
    node_id: u32,
    frame_offset: (f64, f64),
    force: bool,
    watch: bool,
) -> Result<(gpui_cef::FramePayload, Value, (f64, f64)), Trouble> {
    let params = if watch {
        json!({ "node_id": node_id, "force": force, "watch": watch })
    } else {
        json!({ "node_id": node_id, "force": force })
    };
    let (payload, resp) = renderer_call(bridge, frame_id, "aim", &params, Duration::from_secs(3))?;
    let x = resp["x"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing x".into()))?
        + frame_offset.0;
    let y = resp["y"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing y".into()))?
        + frame_offset.1;
    Ok((payload, resp, (x, y)))
}

impl Page {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, TabState> {
        super::lock_mutex(&self.session.state.0)
    }
    /// Returns a pooled, live DevTools session for `target`, preferring an
    /// in-process CEF FFI transport when `ffi` is provided and alive, and
    /// falling back to the DevTools pipe otherwise. If a cached Pipe session
    /// exists and a live `ffi` handle is provided, upgrades the pooled session
    /// to FFI.
    pub fn attach_with_ffi(target: &str, ffi: Option<Arc<DevToolsFfi>>) -> Result<Self, String> {
        let live_ffi = ffi.filter(|f| f.is_alive());
        if let Some(existing) = try_get_live_session(target, live_ffi.is_some()) {
            return Ok(Self {
                target: target.to_string(),
                session: existing,
            });
        }

        // Serialize initialization per target so concurrent callers share one
        // session and never spawn duplicate `devtools-events-*` pump threads.
        let target_lock = attach_lock_for(target);
        let _attach_guard = target_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(existing) = try_get_live_session(target, live_ffi.is_some()) {
            return Ok(Self {
                target: target.to_string(),
                session: existing,
            });
        }

        let (transport, rx) = if let Some(ffi) = live_ffi {
            let rx = ffi.events(None);
            (Transport::Ffi(ffi), rx)
        } else {
            let session = Session::attach(target)?;
            let rx = session.events()?;
            (Transport::Pipe(session), rx)
        };

        let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        let state = Arc::new((Mutex::new(TabState::new()), Condvar::new()));
        let tab_session = Arc::new(TabSession {
            id: session_id,
            transport,
            state: Arc::clone(&state),
        });

        let pump_state = Arc::clone(&state);
        let pump_target = target.to_string();
        let pump_tab: Weak<TabSession> = Arc::downgrade(&tab_session);

        let _ = thread::Builder::new()
            .name(format!(
                "devtools-events-{}",
                &target[..target.len().min(8)]
            ))
            .spawn(move || {
                while let Ok(event) = rx.recv() {
                    dispatch_devtools_event(&event, &pump_tab, &pump_state);
                }
                {
                    let mut st = pump_state
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.dead = true;
                    st.loading = false;
                }
                pump_state.1.notify_all();
                evict_if_same(&pump_target, session_id);
            });

        // Enable domains once per session; ignore non-fatal errors so pages
        // with restricted targets still work.
        // Do NOT call `Runtime.enable` eagerly: it activates V8 Inspector
        // console serialization, which triggers `Error.prepareStackTrace`
        // anti-bot detection. Console logs are captured natively via CEF
        // `DisplayHandler::on_console_message` in `Webview::console_logs`.
        let _ = tab_session.call_on(None, "Page.enable", json!({}), ANSWER);
        seed_frame_state(&tab_session);
        let _ = tab_session.call_on(None, "Network.enable", json!({}), ANSWER);
        let _ = tab_session.call_on(
            None,
            "Page.setInterceptFileChooserDialog",
            json!({ "enabled": true }),
            ANSWER,
        );
        let _ = tab_session.call_on(
            None,
            "Target.setAutoAttach",
            json!({
                "autoAttach": true,
                "waitForDebuggerOnStart": false,
                "flatten": true,
            }),
            ANSWER,
        );
        // Allow the event-pump thread to drain any synchronous
        // `Target.attachedToTarget` events emitted during `setAutoAttach`.
        thread::sleep(Duration::from_millis(5));

        {
            let mut pool = sessions_pool()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pool.insert(target.to_string(), Arc::clone(&tab_session));
        }

        Ok(Self {
            target: target.to_string(),
            session: tab_session,
        })
    }

    /// Whether `target`'s pooled DevTools session holds state its page would
    /// lose by being unloaded (see `TabState::has_live_state`). Cheap: two
    /// uncontended locks, no DevTools round trip. A page with no session
    /// holds none.
    pub fn has_live_state(target: &str) -> bool {
        let session = sessions_pool()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(target)
            .cloned();
        session.is_some_and(|session| {
            session
                .state
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .has_live_state()
        })
    }

    /// Evicts `target` from the session pool, detaching its session when the
    /// last handle is dropped.
    pub fn evict(target: &str) {
        let mut pool = sessions_pool()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.remove(target);
    }

    /// Evicts `target` from the session pool and asynchronously disables file
    /// chooser interception on the evicted session so native `<input type="file">`
    /// pickers work again on borrowed human windows without blocking the caller.
    pub fn detach_and_evict(target: &str) {
        let session = {
            let mut pool = sessions_pool()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pool.remove(target)
        };
        if let Some(session) = session {
            if !session.is_dead() {
                let _ = thread::spawn(move || {
                    let _ = session.call_on(
                        None,
                        "Page.setInterceptFileChooserDialog",
                        json!({ "enabled": false }),
                        Duration::from_millis(500),
                    );
                    drop(session);
                });
            }
        }
    }

    fn with_state(&self, change: impl FnOnce(&mut TabState)) {
        change(&mut self.lock_state());
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.call_on_timeout(None, method, params, ANSWER)
    }

    fn call_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.call_on_timeout(None, method, params, timeout)
    }

    fn call_on(
        &self,
        child_session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.call_on_timeout(child_session, method, params, ANSWER)
    }

    fn call_on_timeout(
        &self,
        child_session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        match self.session.call_on(child_session, method, params, timeout) {
            Ok(value) => Ok(value),
            Err(err) => {
                if let Some(cid) = child_session {
                    if is_session_dead_error(&err) {
                        let mut st = self.lock_state();
                        st.child_frames.remove(cid);
                    }
                } else if is_session_dead_error(&err) {
                    self.session.mark_dead();
                    evict_if_same(&self.target, self.session.id);
                }
                Err(err)
            }
        }
    }

    /// Current navigation sequence counter incremented on main-frame
    /// navigations and same-document navigations.
    pub fn nav_seq(&self) -> u64 {
        self.lock_state().nav_seq
    }

    /// Counter of main-frame same-document navigations (history API, hash
    /// changes, SPA back/forward), which keep the loader id. Take it with the
    /// document before navigating and pass it to `wait_for_loader_change`.
    pub fn same_document_seq(&self) -> u64 {
        self.lock_state().same_document_seq
    }

    /// Cached main-frame loader id maintained by the DevTools event pump,
    /// avoiding a CDP round-trip when already known.
    pub fn cached_loader_id(&self) -> Option<String> {
        self.lock_state().loader_id.clone()
    }

    /// Whether the event pump currently sees the main frame as loading.
    pub fn is_loading(&self) -> bool {
        self.lock_state().loading
    }

    /// Whether the page has not finished loading: the event pump sees the
    /// main frame loading, or `document.readyState` is not yet "complete".
    /// Asks the page only when the event pump thinks it is done.
    pub fn still_loading(&self) -> bool {
        self.is_loading()
            || self
                .ask("document.readyState")
                .ok()
                .and_then(|state| state.as_str().map(|s| s != "complete"))
                .unwrap_or(false)
    }

    /// Non-blocking check for any open JavaScript dialog on a pooled session
    /// without issuing a CDP call or spawning a background task.
    pub fn cached_pending_dialog(target: &str) -> Option<Value> {
        let session = {
            let pool = sessions_pool()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pool.get(target).cloned()?
        };
        let st = session
            .state
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.pending_dialog.clone()
    }

    /// Returns the cached main-frame URL from `TabState` without any DevTools IPC.
    pub fn cached_main_url(&self) -> Option<String> {
        self.lock_state().main_url.clone()
    }

    /// What names the document showing. It changes when the page goes
    /// somewhere else, which is when refs into it stop meaning anything.
    pub fn document(&self) -> Result<String, String> {
        let tree = self.call("Page.getFrameTree", json!({}))?;
        let loader = tree["frameTree"]["frame"]["loaderId"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "the page has no document".to_string())?;
        let mut st = self.lock_state();
        if st.loader_id.is_none() {
            st.loader_id = Some(loader.clone());
        }
        if st.main_frame_id.is_none() {
            if let Some(id) = tree["frameTree"]["frame"]["id"].as_str() {
                st.main_frame_id = Some(id.to_string());
            }
        }
        Ok(loader)
    }

    /// Zero-CDP renderer shared-memory snapshot fast path.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub fn snapshot_fast(
        &self,
        bridge: &gpui_cef::RendererBridge,
        interactive: bool,
        scope: Scope,
        selector: Option<&str>,
        root_renderer: Option<(String, u32)>,
        prev_renderer_refs: Option<&HashMap<(String, u32), String>>,
        next_ref_start: usize,
    ) -> Result<SnapshotResult, String> {
        self.snapshot_fast_with_options(
            bridge,
            Options {
                interactive,
                ..Options::default()
            },
            scope,
            selector,
            root_renderer,
            prev_renderer_refs,
            next_ref_start,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn snapshot_fast_with_options(
        &self,
        bridge: &gpui_cef::RendererBridge,
        options: Options,
        scope: Scope,
        selector: Option<&str>,
        root_renderer: Option<(String, u32)>,
        prev_renderer_refs: Option<&HashMap<(String, u32), String>>,
        next_ref_start: usize,
    ) -> Result<SnapshotResult, String> {
        let scope_str = match scope {
            Scope::Viewport => "viewport",
            Scope::Full => "full",
            Scope::Subtree => "subtree",
        };
        let mut params = json!({
            "interactive": options.interactive,
            "scope": scope_str,
            "max_refs": options.max_refs,
        });
        if let Some(sel) = selector {
            params["selector"] = json!(sel);
        }
        if let Some((_, node_id)) = root_renderer {
            params["root_node_id"] = json!(node_id);
        }
        let params_json = params.to_string();

        let payloads = if let Some((ref root_frame, _)) = root_renderer {
            vec![bridge.request_frame(
                root_frame,
                "extract",
                &params_json,
                Duration::from_secs(2),
            )?]
        } else {
            bridge.request_all_frames("extract", &params_json, Duration::from_secs(2))?
        };
        if payloads.is_empty() {
            return Err("no renderer frames responded".to_string());
        }

        let single_target = root_renderer.is_some() || selector.is_some();
        let mut frames = Vec::with_capacity(payloads.len());
        for payload in payloads {
            let extract = snapshot::RendererExtract::from_slice(&payload.bytes)?;
            if !extract.ok {
                if payload.is_main || single_target {
                    return Err(extract
                        .error
                        .unwrap_or_else(|| "renderer extract failed".to_string()));
                }
                continue;
            }
            frames.push(snapshot::RendererFrameInput {
                frame_id: payload.frame_id,
                is_main: payload.is_main,
                url: payload.url,
                data: extract,
            });
        }
        if frames.is_empty() {
            return Err("no valid renderer frames extracted".to_string());
        }

        let main = frames.iter().find(|f| f.is_main).unwrap_or(&frames[0]);
        let title = main.data.title.clone();
        let url = if !main.data.url.is_empty() {
            main.data.url.clone()
        } else {
            main.url.clone()
        };

        let (snapshot, next_ref) = snapshot::build_from_renderer_with_options(
            &frames,
            options,
            prev_renderer_refs,
            next_ref_start,
        );
        let document = match self.cached_loader_id() {
            Some(id) => id,
            None => self.document()?,
        };

        Ok(SnapshotResult {
            document,
            title,
            url,
            snapshot,
            dialog: self.pending_dialog(),
            next_ref,
        })
    }

    /// Fast, scoped snapshot with full [`Options`], stable ref preservation,
    /// and OOPIF cross-origin iframe stitching.
    pub fn snapshot_scoped_with_options(
        &self,
        options: Options,
        scope: Scope,
        selector: Option<&str>,
        root_node: Option<i64>,
        prev_node_to_ref: Option<&HashMap<i64, String>>,
        next_ref_start: usize,
    ) -> Result<SnapshotResult, String> {
        let document = self.document()?;
        let tree = self.call("Accessibility.getFullAXTree", json!({}))?;
        let mut nodes = tree["nodes"].as_array().cloned().unwrap_or_default();

        if let Some(sel) = selector {
            let root_backend_id = self.find(sel)?;
            nodes = snapshot::filter_subtree(&nodes, root_backend_id);
        } else if let Some(node_id) = root_node {
            nodes = snapshot::filter_subtree(&nodes, node_id);
        }

        // One fast JS evaluation for metadata, viewport geometry, and whether
        // any secret input fields exist on the page (zero innerText read).
        let meta = self
            .ask(
                "(() => {
                    let secretCount = 0;
                    let iframeCount = 0;
                    const check = (root, depth) => {
                        if (!root || !root.querySelectorAll || depth > 8) return;
                        const inputs = root.querySelectorAll('input[type=\"password\"], input[autocomplete], textarea[autocomplete]');
                        for (const el of inputs) {
                            if ((el.type || '').toLowerCase() === 'password') {
                                secretCount++;
                                continue;
                            }
                            const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
                            if (ac.split(/\\s+/).some(t =>
                                t.startsWith('cc-') ||
                                t === 'one-time-code' ||
                                t === 'current-password' ||
                                t === 'new-password'
                            )) {
                                secretCount++;
                            }
                        }
                        const frames = root.querySelectorAll('iframe');
                        iframeCount += frames.length;
                        for (const f of frames) {
                            try {
                                if (f.contentDocument) check(f.contentDocument, depth + 1);
                            } catch (_) {
                                secretCount++;
                            }
                        }
                    };
                    try {
                        check(document, 0);
                    } catch (_) {
                        secretCount = 1;
                    }
                    const d = document.documentElement;
                    const b = document.body;
                    const pageH = Math.max(
                        d ? d.scrollHeight : 0,
                        b ? b.scrollHeight : 0,
                        window.innerHeight || 0
                    );
                    return {
                        title: document.title || '',
                        url: location.href || '',
                        scrollX: window.scrollX || 0,
                        scrollY: window.scrollY || 0,
                        viewportW: window.innerWidth || 0,
                        viewportH: window.innerHeight || 0,
                        pageH,
                        secretCount,
                        iframeCount
                    };
                })()",
            )
            .unwrap_or_else(|_| {
                json!({
                    "title": "",
                    "url": "",
                    "scrollX": 0.0,
                    "scrollY": 0.0,
                    "viewportW": 0.0,
                    "viewportH": 0.0,
                    "pageH": 0.0,
                    "secretCount": 1,
                    "iframeCount": 0
                })
            });

        let title = meta["title"].as_str().unwrap_or_default().to_string();
        let url = meta["url"].as_str().unwrap_or_default().to_string();
        let scroll_x = meta["scrollX"].as_f64().unwrap_or(0.0);
        let scroll_y = meta["scrollY"].as_f64().unwrap_or(0.0);
        let viewport_w = meta["viewportW"].as_f64().unwrap_or(0.0);
        let viewport_h = meta["viewportH"].as_f64().unwrap_or(0.0);
        let page_h = meta["pageH"].as_f64().unwrap_or(viewport_h);
        let secret_count = meta["secretCount"].as_u64().unwrap_or(1);
        let iframe_count = meta["iframeCount"].as_u64().unwrap_or(0);

        let secret = if secret_count == 0 {
            HashSet::new()
        } else {
            self.secret_fields_targeted_on(None).map_err(|error| {
                format!("The page's fields could not be checked for secrets: {error}")
            })?
        };

        let viewport = if scope == Scope::Viewport && viewport_w > 0.0 && viewport_h > 0.0 {
            self.call(
                "DOMSnapshot.captureSnapshot",
                json!({ "computedStyles": [] }),
            )
            .ok()
            .and_then(|snap| {
                compute_viewport_info(
                    &snap, &nodes, scroll_x, scroll_y, viewport_w, viewport_h, page_h,
                )
            })
        } else {
            None
        };

        let (main_snap, mut next_ref) = snapshot::build_with_refs(
            &nodes,
            &secret,
            options,
            viewport.as_ref(),
            prev_node_to_ref,
            next_ref_start,
        );

        let snapshot = if selector.is_none() && root_node.is_none() {
            let mut frames: Vec<(String, ChildFrame)> = {
                let st = self.lock_state();
                st.child_frames
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            };
            if frames.is_empty() && iframe_count == 0 {
                main_snap
            } else {
                frames.sort_by(|a, b| a.0.cmp(&b.0));
                let mut frame_snaps = Vec::new();
                let mut covered_urls = HashSet::new();
                let mut used_bytes = main_snap.text.len();
                let mut used_refs = main_snap.refs.len();
                let mut included_frames = 0usize;

                let mut can_add_frames = true;
                let mut append_frame_ax = |session: Option<&str>,
                                           params: Value,
                                           label: String,
                                           store_cid: String|
                 -> bool {
                    if included_frames >= MAX_CDP_IFRAMES {
                        return false;
                    }
                    let header_len = "\n- iframe \"\"\n".len() + label.len();
                    let remaining_bytes = options.max_bytes.saturating_sub(used_bytes);
                    let remaining_refs = options.max_refs.saturating_sub(used_refs);
                    if remaining_bytes <= header_len || (options.interactive && remaining_refs == 0)
                    {
                        return true;
                    }
                    let Ok(child_tree) =
                        self.call_on(session, "Accessibility.getFullAXTree", params)
                    else {
                        return true;
                    };
                    let child_nodes = child_tree["nodes"].as_array().cloned().unwrap_or_default();
                    if child_nodes.is_empty() {
                        return true;
                    }
                    // Check secret fields inside OOPIF child sessions (fail-closed)
                    // and reuse root-session secrets for same-process subframes.
                    let child_secret = match session {
                        Some(cid) => match self.secret_fields_targeted_on(Some(cid)) {
                            Ok(found) => Some(found),
                            Err(_) => return true,
                        },
                        None => None,
                    };
                    let frame_secret = child_secret.as_ref().unwrap_or(&secret);
                    let child_options = Options {
                        max_bytes: remaining_bytes - header_len,
                        max_refs: remaining_refs,
                        ..options
                    };
                    let (child_snap, updated_next_ref) = snapshot::build_with_refs(
                        &child_nodes,
                        frame_secret,
                        child_options,
                        None,
                        prev_node_to_ref,
                        next_ref,
                    );
                    if child_snap.refs.is_empty() && child_snap.text.trim().starts_with('(') {
                        return true;
                    }
                    let indented_bytes: usize = child_snap
                        .text
                        .lines()
                        .filter(|l| !l.is_empty())
                        .map(|l| 2 + l.len() + 1)
                        .sum();
                    if used_bytes + header_len + indented_bytes > options.max_bytes {
                        return true;
                    }
                    used_bytes += header_len + indented_bytes;
                    used_refs += child_snap.refs.len();
                    included_frames += 1;
                    next_ref = updated_next_ref;
                    frame_snaps.push((label, store_cid, child_snap));
                    included_frames < MAX_CDP_IFRAMES
                };

                // 1. Cross-site OOPIF child sessions from Target.setAutoAttach.
                for (cid, frame) in frames {
                    if !can_add_frames {
                        break;
                    }
                    let label = if !frame.url.is_empty() {
                        covered_urls.insert(frame.url.clone());
                        frame.url
                    } else {
                        frame.title
                    };
                    can_add_frames = append_frame_ax(Some(&cid), json!({}), label, cid.clone());
                }

                // 2. Same-process child iframes (including different-port localhost/127.0.0.1)
                // via Page.getFrameTree + Accessibility.getFullAXTree({ frameId }).
                if iframe_count > 0 && can_add_frames {
                    if let Ok(ft) = self.call("Page.getFrameTree", json!({})) {
                        let mut stack: Vec<(&Value, usize)> = ft["frameTree"]["childFrames"]
                            .as_array()
                            .map(|a| a.iter().map(|v| (v, 1)).collect())
                            .unwrap_or_default();
                        while let Some((entry, depth)) = stack.pop() {
                            if !can_add_frames {
                                break;
                            }
                            if depth < MAX_CDP_IFRAME_DEPTH {
                                if let Some(sub) = entry["childFrames"].as_array() {
                                    stack.extend(sub.iter().map(|v| (v, depth + 1)));
                                }
                            }
                            let Some(fid) = entry["frame"]["id"].as_str() else {
                                continue;
                            };
                            let furl = entry["frame"]["url"].as_str().unwrap_or_default();
                            if furl.is_empty()
                                || furl == "about:blank"
                                || covered_urls.contains(furl)
                            {
                                continue;
                            }
                            covered_urls.insert(furl.to_string());
                            can_add_frames = append_frame_ax(
                                None,
                                json!({ "frameId": fid }),
                                furl.to_string(),
                                String::new(),
                            );
                        }
                    }
                }

                if frame_snaps.is_empty() {
                    main_snap
                } else {
                    snapshot::merge_frame_snapshots(main_snap, frame_snaps)
                }
            }
        } else {
            main_snap
        };

        Ok(SnapshotResult {
            document,
            title,
            url,
            snapshot,
            dialog: self.pending_dialog(),
            next_ref,
        })
    }

    /// The first element matching a CSS selector.
    fn find(&self, selector: &str) -> Result<i64, String> {
        let document = self.call("DOM.getDocument", json!({ "depth": 0 }))?;
        let root = document["root"]["nodeId"].as_i64().unwrap_or(0);
        let found = self.call(
            "DOM.querySelector",
            json!({ "nodeId": root, "selector": selector }),
        )?;
        let node = found["nodeId"].as_i64().filter(|node| *node != 0);
        let node = node.ok_or_else(|| format!("Nothing on the page matches `{selector}`."))?;
        let described = self.call("DOM.describeNode", json!({ "nodeId": node }))?;
        described["node"]["backendNodeId"]
            .as_i64()
            .ok_or_else(|| "the element has no id".to_string())
    }

    /// Targeted lookup of secret fields (passwords, cards, one-time codes)
    /// across the target document and same-process subframes (or an OOPIF
    /// `child_session` when `Some`) without serializing the entire DOM via
    /// `DOM.getFlattenedDocument`.
    fn secret_fields_targeted_on(
        &self,
        child_session: Option<&str>,
    ) -> Result<HashSet<i64>, String> {
        self.call_on(child_session, "DOM.enable", json!({}))?;
        let _ = self.call_on(child_session, "DOM.getDocument", json!({ "depth": 0 }));
        let search = self.call_on(
            child_session,
            "DOM.performSearch",
            json!({
                "query": "input[type=\"password\"], input[autocomplete], textarea[autocomplete]",
                "includeUserAgentShadowDOM": true,
            }),
        )?;
        let search_id = search["searchId"]
            .as_str()
            .ok_or_else(|| "DOM.performSearch returned no searchId".to_string())?;
        let count = search["resultCount"].as_u64().unwrap_or(0);
        let mut hidden = HashSet::new();
        let fetch_res = if count > 0 {
            self.call_on(
                child_session,
                "DOM.getSearchResults",
                json!({
                    "searchId": search_id,
                    "fromIndex": 0,
                    "toIndex": count,
                }),
            )
        } else {
            Ok(json!({ "nodeIds": [] }))
        };
        if let Ok(results) = fetch_res {
            if let Some(node_ids) = results["nodeIds"].as_array() {
                for id in node_ids.iter().filter_map(Value::as_i64) {
                    if id == 0 {
                        continue;
                    }
                    if let Ok(described) =
                        self.call_on(child_session, "DOM.describeNode", json!({ "nodeId": id }))
                    {
                        let node = &described["node"];
                        if is_secret_field(node) {
                            if let Some(backend_id) = node["backendNodeId"].as_i64() {
                                hidden.insert(backend_id);
                            }
                        }
                    }
                }
            }
        }
        let _ = self.call_on(
            child_session,
            "DOM.discardSearchResults",
            json!({ "searchId": search_id }),
        );
        Ok(hidden)
    }

    /// Reads the center of `node` from `DOM.getContentQuads` without scrolling.
    fn quads_middle_in(
        &self,
        child_session: Option<&str>,
        node: i64,
    ) -> Result<(f64, f64), Trouble> {
        let quads = self
            .call_on(
                child_session,
                "DOM.getContentQuads",
                json!({ "backendNodeId": node }),
            )
            .map_err(gone_or_failed)?;
        let quad = quads["quads"]
            .as_array()
            .and_then(|quads| quads.first())
            .and_then(Value::as_array)
            .filter(|quad| quad.len() == 8);
        let Some(quad) = quad else {
            return Err(Trouble::Failed(
                "The element takes up no room on the page, so there is nowhere to click it.".into(),
            ));
        };
        let at = |index: usize| quad[index].as_f64().unwrap_or(0.);
        let x = (at(0) + at(2) + at(4) + at(6)) / 4.;
        let y = (at(1) + at(3) + at(5) + at(7)) / 4.;
        Ok((x, y))
    }

    /// The middle of an element in `child_session` (or the main frame when
    /// `None`), after bringing it into view.
    pub fn middle_of_in(
        &self,
        child_session: Option<&str>,
        node: i64,
    ) -> Result<(f64, f64), Trouble> {
        self.call_on(
            child_session,
            "DOM.scrollIntoViewIfNeeded",
            json!({ "backendNodeId": node }),
        )
        .map_err(gone_or_failed)?;
        self.quads_middle_in(child_session, node)
    }

    /// Races one animation frame against an 18ms timer. The CDP deadline
    /// bounds the wait when a background OSR tab throttles both callbacks.
    fn wait_one_frame(&self, child_session: Option<&str>) {
        let _ = self.call_on_timeout(
            child_session,
            "Runtime.evaluate",
            json!({
                "expression": "new Promise((resolve) => { const t = setTimeout(resolve, 18); requestAnimationFrame(() => { clearTimeout(t); resolve(); }); })",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Duration::from_millis(250),
        );
    }

    /// What is on top at a point, if it is not `node`, something inside it,
    /// or something it is inside.
    fn cover_at_in(
        &self,
        child_session: Option<&str>,
        node: i64,
        (x, y): (f64, f64),
    ) -> Result<Option<String>, Trouble> {
        let hit = self.call_on(
            child_session,
            "DOM.getNodeForLocation",
            json!({ "x": x.round() as i64, "y": y.round() as i64, "includeUserAgentShadowDOM": true }),
        );
        // Nothing there to hit, as outside the view: let the click say.
        let Some(hit) = hit.ok().and_then(|hit| hit["backendNodeId"].as_i64()) else {
            return Ok(None);
        };
        if hit == node {
            return Ok(None);
        }
        let target = self.object_of_in(child_session, node)?;
        let Ok(other) = self.object_of_in(child_session, hit) else {
            return Ok(None);
        };
        let answer = self.run_on_in(
            child_session,
            &target,
            "function(hit) {
                const inside = (outer, inner) => {
                    for (let node = inner; node; node = node.parentNode || node.host) {
                        if (node === outer) return true;
                    }
                    return false;
                };
                if (inside(this, hit) || inside(hit, this)) return '';
                const element = hit.nodeType === 1 ? hit : hit.parentElement;
                if (!element) return '';
                const text = (element.innerText || element.getAttribute('aria-label') || '')
                    .trim().replace(/\\s+/g, ' ').slice(0, 80);
                const name = element.tagName.toLowerCase()
                    + (element.id ? '#' + element.id : '');
                return text ? name + ' \"' + text + '\"' : name;
            }",
            &[json!({ "objectId": other })],
        )?;
        Ok(answer
            .as_str()
            .filter(|cover| !cover.is_empty())
            .map(str::to_string))
    }

    /// The JavaScript object for an element, to run one of our functions on.
    fn object_of_in(&self, child_session: Option<&str>, node: i64) -> Result<String, Trouble> {
        let resolved = self
            .call_on(
                child_session,
                "DOM.resolveNode",
                json!({ "backendNodeId": node }),
            )
            .map_err(gone_or_failed)?;
        resolved["object"]["objectId"]
            .as_str()
            .map(str::to_string)
            .ok_or(Trouble::Gone)
    }

    /// Runs one of the functions in this file with an element as `this`.
    fn run_on_in(
        &self,
        child_session: Option<&str>,
        object: &str,
        function: &str,
        arguments: &[Value],
    ) -> Result<Value, Trouble> {
        let answer = self.call_on(
            child_session,
            "Runtime.callFunctionOn",
            json!({
                "objectId": object,
                "functionDeclaration": function,
                "arguments": arguments,
                "returnByValue": true,
            }),
        )?;
        extract_eval_result(answer)
    }

    /// Dispatches a CDP input command that may synchronously trigger a JS
    /// modal dialog (`alert` / `confirm` / `prompt`). Chromium blocks the CDP
    /// reply until the dialog is dismissed, while immediately emitting
    /// `Page.javascriptDialogOpening` on the event pump. This helper returns
    /// `Ok(())` as soon as `TabState::pending_dialog` becomes `Some`, so the
    /// caller can surface `receipt.dialog` without timing out.
    fn call_input_dialog_aware(
        &self,
        child_session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<(), String> {
        self.session
            .call_pipeline_dialog_aware(child_session, &[(method, params)], Duration::from_secs(10))
            .map(|_| ())
    }

    fn mouse_in(
        &self,
        child_session: Option<&str>,
        kind: &str,
        (x, y): (f64, f64),
        more: Value,
    ) -> Result<(), String> {
        let mut event = json!({ "type": kind, "x": x, "y": y });
        if let (Some(event), Some(more)) = (event.as_object_mut(), more.as_object()) {
            event.extend(more.clone());
        }
        if kind == "mouseReleased" {
            self.call_input_dialog_aware(child_session, "Input.dispatchMouseEvent", event)
        } else {
            self.call_on(child_session, "Input.dispatchMouseEvent", event)
                .map(|_| ())
        }
    }

    /// Returns whether the tab is still on `before_loader` / `before_nav_seq`
    /// with no dialog, close, or pending/active navigation.
    fn is_tab_quiet(&self, before_loader: &str, before_nav_seq: u64) -> bool {
        let st = self.lock_state();
        !st.dead
            && st.pending_dialog.is_none()
            && !st.loading
            && st.pending_nav.is_none()
            && st.nav_seq == before_nav_seq
            && st.loader_id.as_deref().is_none_or(|id| id == before_loader)
    }

    /// After a plain left click in the main frame, which `aim` armed the
    /// page's click watch for: whether the click started no navigation. The
    /// Navigation API's `navigate` event fires while the click is dispatched,
    /// so the page knows by the time the click is acknowledged, and
    /// [`Self::settle_after_action`]'s wait to see is not needed. `false`
    /// whenever anything is unclear, which leaves it to that wait.
    fn click_changed_nothing(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        before_loader: &str,
        before_nav_seq: u64,
    ) -> bool {
        // A page held by a dialog cannot answer; the settle returns at
        // once for it anyway.
        if !self.is_tab_quiet(before_loader, before_nav_seq) {
            return false;
        }
        let Ok(payload) = bridge.request_frame(frame_id, "click_effects", "{}", CLICK_EFFECTS)
        else {
            return false;
        };
        let Ok(resp) = parse_renderer_json(&payload.bytes) else {
            return false;
        };
        resp["watched"].as_bool() == Some(true) && resp["navigated"].as_bool() == Some(false)
    }

    /// Event-driven settle after an action: waits up to 15ms on `TabState`
    /// `Condvar` to detect whether navigation started. If not, returns `None`
    /// immediately; if navigation started, waits until `!loading` (up to
    /// `follow_timeout`) and returns the new URL.
    pub fn settle_after_action(
        &self,
        before_loader: &str,
        before_nav_seq: u64,
        follow_timeout: Duration,
    ) -> Option<String> {
        let (lock, cvar) = &*self.session.state;
        let detect_deadline = Instant::now() + SETTLE_DETECT;
        let mut st = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if st.pending_dialog.is_some() {
            return None;
        }
        while !st.dead
            && st.pending_dialog.is_none()
            && !st.loading
            && st.nav_seq == before_nav_seq
            && st.loader_id.as_deref().is_none_or(|id| id == before_loader)
        {
            let Some(rem) = detect_deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let (guard, result) = cvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st = guard;
            if result.timed_out() {
                break;
            }
        }
        if st.pending_dialog.is_some() {
            return None;
        }

        let navigated = st.loading
            || st.nav_seq > before_nav_seq
            || st
                .loader_id
                .as_deref()
                .is_some_and(|id| id != before_loader);
        if !navigated {
            return None;
        }

        let now = Instant::now();
        let follow_deadline = now + follow_timeout;
        // A requested navigation that never starts loading (cancelled, or
        // turned into a download) only holds the action this long.
        let pending_deadline = now + PENDING_NAV_GRACE;
        loop {
            if st.dead || st.pending_dialog.is_some() {
                break;
            }
            let deadline = if st.loading {
                follow_deadline
            } else if st.pending_nav.is_some() {
                pending_deadline.min(follow_deadline)
            } else {
                break;
            };
            let Some(rem) = deadline
                .checked_duration_since(Instant::now())
                .filter(|rem| !rem.is_zero())
            else {
                break;
            };
            let (guard, _) = cvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st = guard;
        }
        // Still loading a requested navigation: say where it is going.
        if st.loading {
            if let Some(url) = st.pending_nav.clone().filter(|u| !u.is_empty()) {
                return Some(url);
            }
        }
        let committed = st.main_url.clone();
        drop(st);
        // `location.href` can fail while a document is being swapped; the
        // last committed main-frame URL is the same answer.
        self.address().ok().filter(|u| !u.is_empty()).or(committed)
    }

    /// TOCTOU-free single-call click: scrolls into view, waits one short
    /// animation frame (and briefly stabilizes only if moving), checks
    /// occlusion unless `force`, dispatches click, and settles via events.
    /// Routes CDP commands to `child_session` when the target element lives
    /// inside an OOPIF iframe.
    pub fn click_node_in(
        &self,
        child_session: Option<&str>,
        node: i64,
        button: &str,
        double: bool,
        force: bool,
    ) -> Result<(f64, f64, Option<String>), Trouble> {
        let before_loader = self.document()?;
        let before_nav_seq = self.nav_seq();

        let at1 = self.middle_of_in(child_session, node)?;
        self.wait_one_frame(child_session);
        let at2 = self.quads_middle_in(child_session, node)?;
        let mut at = at2;
        if (at1.0 - at2.0).hypot(at1.1 - at2.1) > 1.0 {
            let deadline = Instant::now() + Duration::from_millis(60);
            let mut prev = at2;
            while Instant::now() < deadline {
                self.wait_one_frame(child_session);
                let cur = self.quads_middle_in(child_session, node)?;
                let dist = (prev.0 - cur.0).hypot(prev.1 - cur.1);
                at = cur;
                if dist <= 1.0 {
                    break;
                }
                prev = cur;
            }
        }
        if !force {
            if let Some(cover) = self.cover_at_in(child_session, node, at)? {
                return Err(Trouble::Covered(cover));
            }
        }
        self.click_at_in(child_session, at, button, double)?;
        let went =
            self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10));
        Ok((at.0, at.1, went))
    }

    /// TOCTOU-free single-call type: scrolls/focuses/clears if `node` is given,
    /// inserts text, verifies input value (with single native-setter fallback),
    /// and settles only when `submit` is true. Routes CDP commands to
    /// `child_session` when the target element lives inside an OOPIF iframe.
    pub fn type_into_in(
        &self,
        child_session: Option<&str>,
        node: Option<i64>,
        text: &str,
        clear: bool,
        submit: bool,
    ) -> Result<TypeOutcome, Trouble> {
        let before_loader = self.document()?;
        let before_nav_seq = self.nav_seq();
        let mut at = None;

        if let Some(n) = node {
            at = Some(self.middle_of_in(child_session, n)?);
            self.call_on(child_session, "DOM.focus", json!({ "backendNodeId": n }))
                .map_err(|_| {
                    Trouble::Failed(
                        "That element can't be typed in: it doesn't take the keyboard.".into(),
                    )
                })?;
            if clear {
                let object = self.object_of_in(child_session, n)?;
                self.run_on_in(
                    child_session,
                    &object,
                    "function() {
                        if (typeof this.select === 'function') this.select();
                        else document.execCommand('selectAll', false, null);
                    }",
                    &[],
                )?;
                self.press_in(child_session, "Backspace", &[])?;
            }
        }

        self.call_on(child_session, "Input.insertText", json!({ "text": text }))?;

        let mut readback = None;
        if let (Some(n), false) = (node, submit) {
            if let Ok(object) = self.object_of_in(child_session, n) {
                // Falls back to the native setter once, then reads the value
                // back so the reply can say when the field didn't take it.
                let answer = self.run_on_in(
                    child_session,
                    &object,
                    "function(expected, wasClear) {
                        const isInput = this instanceof HTMLInputElement;
                        if (!(isInput || this instanceof HTMLTextAreaElement)) {
                            if (this.isContentEditable) {
                                return { kind: 'editable', type: '', value: this.innerText || '' };
                            }
                            return {};
                        }
                        const readback = () => ({
                            kind: isInput ? 'input' : 'textarea',
                            type: isInput ? String(this.type || '').toLowerCase() : '',
                            value: this.value || '',
                        });
                        const current = this.value || '';
                        const mismatch = wasClear
                            ? (current !== expected)
                            : (expected.length > 0 && current.length === 0);
                        if (!mismatch) return readback();
                        const proto = isInput
                            ? HTMLInputElement.prototype
                            : HTMLTextAreaElement.prototype;
                        const desc = Object.getOwnPropertyDescriptor(proto, 'value');
                        if (desc && desc.set) desc.set.call(this, expected);
                        else this.value = expected;
                        this.dispatchEvent(new Event('input', { bubbles: true }));
                        this.dispatchEvent(new Event('change', { bubbles: true }));
                        return readback();
                    }",
                    &[json!({ "value": text }), json!({ "value": clear })],
                );
                readback = answer.ok().as_ref().and_then(field_readback);
            }
        }

        let went = if submit {
            self.press_in(child_session, "Enter", &[])?;
            self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
        } else {
            None
        };

        Ok((at, went, readback))
    }

    /// Pastes `text` (and optional `html`) into the currently focused element
    /// without touching the macOS system clipboard (`NSPasteboard`).
    ///
    /// Dispatches a synthetic `ClipboardEvent('paste', { clipboardData })` so
    /// rich editors and unfocused background OSR windows handle paste reliably,
    /// falling back to `execCommand('insertHTML')` / `Input.insertText` when
    /// not intercepted.
    pub fn paste(&self, text: &str, html: Option<&str>) -> Result<(), Trouble> {
        let text_js = Value::from(text).to_string();
        let html_js = match html {
            Some(h) => Value::from(h).to_string(),
            None => "null".to_string(),
        };
        let expr = format!(
            "(() => {{
                const text = {text_js};
                const html = {html_js};
                const target = document.activeElement || document.body || document.documentElement;
                if (!target) return false;
                try {{
                    const dt = new DataTransfer();
                    dt.setData('text/plain', text);
                    if (html !== null) dt.setData('text/html', html);
                    const ev = new ClipboardEvent('paste', {{
                        bubbles: true,
                        cancelable: true,
                        clipboardData: dt,
                    }});
                    target.dispatchEvent(ev);
                    if (ev.defaultPrevented) return true;
                }} catch (_) {{}}
                if (html !== null && target.isContentEditable) {{
                    try {{
                        if (document.execCommand('insertHTML', false, html)) return true;
                    }} catch (_) {{}}
                }}
                return false;
            }})()"
        );

        let handled = self
            .ask(&expr)
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !handled {
            self.call("Input.insertText", json!({ "text": text }))?;
        }
        Ok(())
    }

    /// Clicks at a point of the page's view.
    pub fn click_at(&self, at: (f64, f64), button: &str, double: bool) -> Result<(), Trouble> {
        self.click_at_in(None, at, button, double)
    }

    fn click_at_in(
        &self,
        child_session: Option<&str>,
        at: (f64, f64),
        button: &str,
        double: bool,
    ) -> Result<(), Trouble> {
        let mut events = Vec::with_capacity(if double { 5 } else { 3 });
        events.push(json!({ "type": "mouseMoved", "x": at.0, "y": at.1 }));
        for count in 1..=if double { 2 } else { 1 } {
            events.push(json!({
                "type": "mousePressed",
                "x": at.0,
                "y": at.1,
                "button": button,
                "clickCount": count,
            }));
            events.push(json!({
                "type": "mouseReleased",
                "x": at.0,
                "y": at.1,
                "button": button,
                "clickCount": count,
            }));
        }
        let commands: Vec<(&str, Value)> = events
            .into_iter()
            .map(|ev| ("Input.dispatchMouseEvent", ev))
            .collect();
        self.session.call_pipeline_dialog_aware(
            child_session,
            &commands,
            Duration::from_secs(10),
        )?;
        Ok(())
    }

    /// Moves the pointer to a point of the page's view.
    pub fn hover_at(&self, at: (f64, f64)) -> Result<(), Trouble> {
        Ok(self.mouse_in(None, "mouseMoved", at, json!({}))?)
    }

    /// Brings `node` (in `child_session` if inside an OOPIF iframe) into view
    /// and moves the pointer to its center.
    pub fn hover_node_in(
        &self,
        child_session: Option<&str>,
        node: i64,
    ) -> Result<(f64, f64), Trouble> {
        let at = self.middle_of_in(child_session, node)?;
        self.mouse_in(child_session, "mouseMoved", at, json!({}))?;
        Ok(at)
    }

    /// Brings an element in `child_session` (or main frame) into view.
    pub fn scroll_to_in(&self, child_session: Option<&str>, node: i64) -> Result<(), Trouble> {
        self.middle_of_in(child_session, node).map(|_| ())
    }

    /// Scrolls the page by `(dx, dy)` pixels, as a wheel over its middle
    /// would, and waits for the scroll to land (see [`Self::scroll_at`]).
    pub fn scroll_by(&self, dx: f64, dy: f64) -> Result<Option<ScrollReport>, Trouble> {
        let metrics = self.call("Page.getLayoutMetrics", json!({}))?;
        let view = &metrics["cssVisualViewport"];
        let middle = (
            view["clientWidth"].as_f64().unwrap_or(800.) / 2.,
            view["clientHeight"].as_f64().unwrap_or(600.) / 2.,
        );
        self.scroll_at(middle, dx, dy)
    }

    /// Dispatches a `mouseWheel` event at viewport coordinates `at`, then
    /// waits (at most about a second) until the scrollers under `at` have
    /// moved and held still, or have plainly not moved. Chromium answers the
    /// wheel before the compositor applies it, so without this a snapshot
    /// taken next would show the page as it was. `None` when the scrollers
    /// could not be watched (e.g. the wheel is over a cross-origin frame).
    pub fn scroll_at(
        &self,
        at: (f64, f64),
        dx: f64,
        dy: f64,
    ) -> Result<Option<ScrollReport>, Trouble> {
        let watched = self.scroll_chain_at(at);
        let dispatched = self.mouse_in(
            None,
            "mouseWheel",
            at,
            json!({ "deltaX": dx, "deltaY": dy }),
        );
        let report = match (&dispatched, watched) {
            (Ok(()), Some((chain, baseline))) => {
                self.await_scroll(&chain, baseline, ScrollAxis::from_delta(dx, dy))
            }
            _ => None,
        };
        let _ = self.call_timeout(
            "Runtime.releaseObjectGroup",
            json!({ "objectGroup": SCROLL_WATCH_GROUP }),
            SCROLL_SAMPLE_TIMEOUT,
        );
        dispatched?;
        Ok(report)
    }

    /// The scrollers a wheel at `at` could move, innermost first and the
    /// window last, held as a remote array, with their offsets now.
    fn scroll_chain_at(&self, (x, y): (f64, f64)) -> Option<(String, Vec<f64>)> {
        let answer = self
            .call_timeout(
                "Runtime.evaluate",
                json!({
                    "expression": format!("({SCROLL_CHAIN_JS})({x}, {y})"),
                    "objectGroup": SCROLL_WATCH_GROUP,
                    "returnByValue": false,
                }),
                SCROLL_SAMPLE_TIMEOUT,
            )
            .ok()?;
        if answer.get("exceptionDetails").is_some() {
            return None;
        }
        let chain = answer["result"]["objectId"].as_str()?.to_string();
        let baseline = self.scroll_sample(&chain)?;
        Some((chain, baseline))
    }

    /// The current offsets of a chain from [`Self::scroll_chain_at`].
    fn scroll_sample(&self, chain: &str) -> Option<Vec<f64>> {
        let answer = self
            .call_timeout(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": chain,
                    "functionDeclaration": SCROLL_SAMPLE_JS,
                    "returnByValue": true,
                }),
                SCROLL_SAMPLE_TIMEOUT,
            )
            .ok()?;
        extract_eval_result(answer)
            .ok()?
            .as_array()?
            .iter()
            .map(Value::as_f64)
            .collect()
    }

    /// Polls `chain` until [`ScrollWatch`] says the scroll is over.
    fn await_scroll(
        &self,
        chain: &str,
        baseline: Vec<f64>,
        axis: Option<ScrollAxis>,
    ) -> Option<ScrollReport> {
        let started = Instant::now();
        let mut watch = ScrollWatch::with_axis(baseline, axis);
        loop {
            thread::sleep(scroll_settle::POLL);
            let sample = self.scroll_sample(chain)?;
            if let Some(report) = watch.observe(sample, started.elapsed()) {
                return Some(report);
            }
        }
    }

    /// Dispatches a low-level mouse action (`click`, `move`, `down`, `up`, or
    /// `wheel`) at viewport CSS coordinates `at`.
    pub fn mouse_action(
        &self,
        action: &str,
        at: (f64, f64),
        button: &str,
        double: bool,
        delta: (f64, f64),
        modifiers: &[String],
    ) -> Result<(), Trouble> {
        let mods = modifiers_bitmask(modifiers);
        let buttons = button_bitmask(button);
        match action {
            "click" => {
                self.mouse_in(None, "mouseMoved", at, json!({ "modifiers": mods }))?;
                for count in 1..=if double { 2 } else { 1 } {
                    self.mouse_in(
                        None,
                        "mousePressed",
                        at,
                        json!({
                            "button": button,
                            "buttons": buttons,
                            "clickCount": count,
                            "modifiers": mods,
                        }),
                    )?;
                    self.mouse_in(
                        None,
                        "mouseReleased",
                        at,
                        json!({
                            "button": button,
                            "buttons": 0,
                            "clickCount": count,
                            "modifiers": mods,
                        }),
                    )?;
                }
                Ok(())
            }
            "move" => Ok(self.mouse_in(None, "mouseMoved", at, json!({ "modifiers": mods }))?),
            "down" => Ok(self.mouse_in(
                None,
                "mousePressed",
                at,
                json!({
                    "button": button,
                    "buttons": buttons,
                    "clickCount": 1,
                    "modifiers": mods,
                }),
            )?),
            "up" => Ok(self.mouse_in(
                None,
                "mouseReleased",
                at,
                json!({
                    "button": button,
                    "buttons": 0,
                    "clickCount": 1,
                    "modifiers": mods,
                }),
            )?),
            "wheel" => Ok(self.mouse_in(
                None,
                "mouseWheel",
                at,
                json!({
                    "deltaX": delta.0,
                    "deltaY": delta.1,
                    "modifiers": mods,
                }),
            )?),
            other => Err(Trouble::Failed(format!("Unknown mouse action: {other:?}"))),
        }
    }

    /// Drags with the left mouse button from `start` to `end` in `steps`
    /// linearly interpolated moves (clamped to `1..=50`).
    pub fn drag_and_drop(
        &self,
        start: (f64, f64),
        end: (f64, f64),
        steps: usize,
    ) -> Result<(), Trouble> {
        self.mouse_in(None, "mouseMoved", start, json!({}))?;
        self.mouse_in(
            None,
            "mousePressed",
            start,
            json!({ "button": "left", "buttons": 1, "clickCount": 1 }),
        )?;
        for point in interpolate_drag_points(start, end, steps) {
            self.mouse_in(
                None,
                "mouseMoved",
                point,
                json!({ "button": "left", "buttons": 1 }),
            )?;
        }
        self.mouse_in(
            None,
            "mouseReleased",
            end,
            json!({ "button": "left", "buttons": 0, "clickCount": 1 }),
        )?;
        Ok(())
    }

    /// Presses (`"press"`), holds (`"down"`), or releases (`"up"`) a key, with
    /// modifiers held.
    pub fn press_action(
        &self,
        key: &str,
        modifiers: &[String],
        action: &str,
    ) -> Result<(), Trouble> {
        self.press_action_in(None, key, modifiers, action)
    }

    fn press_in(
        &self,
        child_session: Option<&str>,
        key: &str,
        modifiers: &[String],
    ) -> Result<(), Trouble> {
        self.press_action_in(child_session, key, modifiers, "press")
    }

    fn press_action_in(
        &self,
        child_session: Option<&str>,
        key: &str,
        modifiers: &[String],
        action: &str,
    ) -> Result<(), Trouble> {
        let Some(key) = Key::named(key) else {
            return Err(Trouble::Failed(format!(
                "There is no key called {key:?}. Use a name such as Enter, Escape, Tab, \
                 Backspace, ArrowDown, PageDown or Space, or a single character."
            )));
        };
        let held = modifiers_bitmask(modifiers);
        let mut event = json!({
            "key": key.key,
            "code": key.code,
            "windowsVirtualKeyCode": key.virtual_key,
            "nativeVirtualKeyCode": key.virtual_key,
            "modifiers": held,
        });
        match action {
            "press" | "down" => {
                // With Control, Option or Command held, a key is a shortcut and
                // writes nothing.
                let writes = key.text.filter(|_| held & 0b111 == 0);
                let down = match writes {
                    Some(text) => {
                        event["text"] = json!(text);
                        "keyDown"
                    }
                    None => "rawKeyDown",
                };
                event["type"] = json!(down);
                // Off-screen macOS Chromium has no NSResponder key bindings, so
                // shortcuts such as Meta+A or Option+ArrowLeft only edit when the
                // editing commands ride along on the key down.
                let commands = mac_editing_commands(&key.code, held);
                if !commands.is_empty() {
                    event["commands"] = json!(commands);
                }
                if action == "press" {
                    let mut up_event = event.clone();
                    up_event["type"] = json!("keyUp");
                    if let Some(obj) = up_event.as_object_mut() {
                        obj.remove("text");
                        obj.remove("commands");
                    }
                    let commands = [
                        ("Input.dispatchKeyEvent", event),
                        ("Input.dispatchKeyEvent", up_event),
                    ];
                    self.session.call_pipeline_dialog_aware(
                        child_session,
                        &commands,
                        Duration::from_secs(10),
                    )?;
                } else {
                    self.call_on(child_session, "Input.dispatchKeyEvent", event)?;
                }
                Ok(())
            }
            "up" => {
                event["type"] = json!("keyUp");
                self.call_on(child_session, "Input.dispatchKeyEvent", event)?;
                Ok(())
            }
            other => Err(Trouble::Failed(format!("Unknown press action: {other:?}"))),
        }
    }

    /// Chooses the options of a select element whose value or label is one
    /// of `wanted`, and says which were chosen. Routes CDP commands to
    /// `child_session` when the target element lives inside an OOPIF iframe.
    pub fn select_in(
        &self,
        child_session: Option<&str>,
        node: i64,
        wanted: &[String],
    ) -> Result<Vec<String>, Trouble> {
        let object = self.object_of_in(child_session, node)?;
        let chosen = self.run_on_in(
            child_session,
            &object,
            "function(wanted) {
                if (!(this instanceof HTMLSelectElement)) return null;
                const chosen = [];
                for (const option of this.options) {
                    const pick = wanted.includes(option.value) || wanted.includes(option.label.trim());
                    if (this.multiple) option.selected = pick;
                    else if (pick && chosen.length === 0) this.value = option.value;
                    if (pick) chosen.push(option.label.trim() || option.value);
                }
                if (chosen.length === 0) return [];
                this.dispatchEvent(new Event('input', { bubbles: true }));
                this.dispatchEvent(new Event('change', { bubbles: true }));
                return this.multiple ? chosen : chosen.slice(0, 1);
            }",
            &[json!({ "value": wanted })],
        )?;
        match chosen.as_array() {
            None => Err(Trouble::Failed(
                "That isn't a select element. Click it, and then click the choice it shows.".into(),
            )),
            Some(chosen) if chosen.is_empty() => Err(Trouble::Failed(
                "None of its options has such a value or label. Take a snapshot to see them."
                    .into(),
            )),
            Some(chosen) => Ok(chosen
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()),
        }
    }

    /// Checks geometry and occlusion in the renderer before dispatching input.
    /// A new document can expose DOM nodes before its first frame.
    #[allow(clippy::too_many_arguments)]
    pub fn click_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        frame_offset: (f64, f64),
        button: &str,
        double: bool,
        force: bool,
        mode: InputMode,
    ) -> Result<(f64, f64, Option<String>), Trouble> {
        let before_loader = match self.cached_loader_id() {
            Some(id) => id,
            None => self.document()?,
        };
        let before_nav_seq = self.nav_seq();

        // A plain left click has the page note whether it starts a
        // navigation (see `click_changed_nothing`).
        let watch = button == "left";
        if mode == InputMode::Fast && watch && !double {
            let (payload, resp) = renderer_call(
                bridge,
                frame_id,
                "tx_click",
                &json!({ "node_id": node_id, "force": force, "watch": watch }),
                Duration::from_secs(3),
            )?;
            let x = resp["x"]
                .as_f64()
                .ok_or_else(|| Trouble::Failed("renderer tx_click missing x".into()))?
                + frame_offset.0;
            let y = resp["y"]
                .as_f64()
                .ok_or_else(|| Trouble::Failed("renderer tx_click missing y".into()))?
                + frame_offset.1;
            let went = if watch
                && payload.is_main
                && resp["watched"].as_bool() == Some(true)
                && resp["navigated"].as_bool() == Some(false)
            {
                None
            } else {
                self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
            };
            return Ok((x, y, went));
        }

        let aim = || renderer_aim_xy(bridge, frame_id, node_id, frame_offset, force, watch);
        let mut target = aim()?;
        if target.1["needs_frame"].as_bool() == Some(true) {
            self.wait_one_frame(None);
            // The frame can move or replace the target. Recheck before sending
            // any input, and never replay an acknowledged click.
            target = aim()?;
            if self.cached_loader_id().as_deref() != Some(before_loader.as_str()) {
                return Err(Trouble::Gone);
            }
        }
        let (payload, resp, at) = target;
        let (x, y) = at;
        let aim_watched = resp["watched"].as_bool() == Some(true);
        let before_nav_hint = bridge.nav_hint_epoch();

        self.click_at(at, button, double)?;
        let went = if watch && payload.is_main && aim_watched {
            if bridge.nav_hint_epoch() == before_nav_hint
                && self.is_tab_quiet(&before_loader, before_nav_seq)
            {
                None
            } else {
                self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
            }
        } else if watch
            && payload.is_main
            && self.click_changed_nothing(bridge, frame_id, &before_loader, before_nav_seq)
        {
            None
        } else {
            self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
        };
        Ok((x, y, went))
    }

    fn resolve_oopif_session(&self, frame_id: &str, frame_url: &str) -> Option<String> {
        let st = self.lock_state();
        st.resolve_oopif_session(frame_id, frame_url)
    }

    /// Renderer-backed fast type: in `Auto`/`Fast` mode without `submit`,
    /// attempts single-hop `tx_type` in the renderer and falls back seamlessly
    /// to `focus_clear` -> `Input.insertText` -> `verify_value` when
    /// `fallback_cdp` is requested (or in `Trusted` / `submit` mode).
    #[allow(clippy::too_many_arguments)]
    pub fn type_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        frame_offset: (f64, f64),
        text: &str,
        clear: bool,
        submit: bool,
        mode: InputMode,
    ) -> Result<TypeOutcome, Trouble> {
        let before_loader = match self.cached_loader_id() {
            Some(id) => id,
            None => self.document()?,
        };
        let before_nav_seq = self.nav_seq();

        if mode != InputMode::Trusted && !submit {
            let (_, resp) = renderer_call(
                bridge,
                frame_id,
                "tx_type",
                &json!({ "node_id": node_id, "text": text, "clear": clear }),
                Duration::from_secs(3),
            )?;
            if resp["fallback_cdp"].as_bool() != Some(true) {
                let at = match (resp["x"].as_f64(), resp["y"].as_f64()) {
                    (Some(x), Some(y)) => Some((x + frame_offset.0, y + frame_offset.1)),
                    _ => None,
                };
                let readback = field_readback(&resp);
                return Ok((at, None, readback));
            }
        }

        let (payload, resp) = renderer_call(
            bridge,
            frame_id,
            "focus_clear",
            &json!({ "node_id": node_id, "clear": clear }),
            Duration::from_secs(3),
        )?;
        let at = match (resp["x"].as_f64(), resp["y"].as_f64()) {
            (Some(x), Some(y)) => Some((x + frame_offset.0, y + frame_offset.1)),
            _ => None,
        };

        let child_session = if frame_id != "main" && !frame_id.is_empty() && !payload.is_main {
            self.resolve_oopif_session(frame_id, &payload.url)
        } else {
            None
        };

        self.call_on(
            child_session.as_deref(),
            "Input.insertText",
            json!({ "text": text }),
        )?;

        let mut readback = None;
        if !submit {
            let verify_params = json!({
                "node_id": node_id,
                "expected": text,
                "was_clear": clear,
            });
            // The renderer falls back to the native setter once, then answers
            // with the value read back.
            readback = renderer_call(
                bridge,
                frame_id,
                "verify_value",
                &verify_params,
                Duration::from_secs(2),
            )
            .ok()
            .as_ref()
            .and_then(|(_, r)| field_readback(r));
        }

        let went = if submit {
            self.press_in(child_session.as_deref(), "Enter", &[])?;
            self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
        } else {
            None
        };

        Ok((at, went, readback))
    }

    /// Executes an atomic multi-step renderer transaction (`op: "tx"`), targeting
    /// `frame_id` when `Some` (non-empty, non-`"main"`) or the main frame when
    /// `None`. Preserves the responding `payload.frame_id` on the returned JSON
    /// object so fused snapshots retain the exact frame id.
    pub fn run_renderer_tx_with_frame(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: Option<&str>,
        tx_params: &Value,
    ) -> Result<Value, Trouble> {
        let target_frame = match frame_id {
            None | Some("") | Some("main") => "",
            Some(fid) => fid,
        };
        let (payload, mut resp) = renderer_call(
            bridge,
            target_frame,
            "tx",
            tx_params,
            Duration::from_secs(3),
        )?;
        if !payload.frame_id.is_empty() {
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("frame_id".to_string(), json!(payload.frame_id));
            }
        }
        Ok(resp)
    }

    /// Renderer-backed fast `<select>` option selection.
    pub fn select_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        wanted: &[String],
    ) -> Result<Vec<String>, Trouble> {
        let (_, resp) = renderer_call(
            bridge,
            frame_id,
            "select",
            &json!({ "node_id": node_id, "wanted": wanted }),
            Duration::from_secs(3),
        )?;
        let chosen = resp["chosen"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(chosen)
    }

    /// Renderer-backed fast hover: scrolls into view via renderer `"aim"`
    /// (`force: true`) and dispatches `mouseMoved` at `at + frame_offset`.
    pub fn hover_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        frame_offset: (f64, f64),
    ) -> Result<(f64, f64), Trouble> {
        let (_, _, at) = renderer_aim_xy(bridge, frame_id, node_id, frame_offset, true, false)?;
        self.hover_at(at)?;
        Ok(at)
    }

    /// Renderer-backed fast scroll-into-view via renderer `"aim"`.
    pub fn scroll_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
    ) -> Result<(), Trouble> {
        self.renderer_node_center(bridge, frame_id, node_id)
            .map(|_| ())
    }

    /// Queries the center `(x, y)` of a renderer-tracked node via renderer
    /// `"aim"` with `force: true` (scrolling it into view first).
    pub fn renderer_node_center(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
    ) -> Result<(f64, f64), Trouble> {
        renderer_aim_xy(bridge, frame_id, node_id, (0.0, 0.0), true, false).map(|(_, _, at)| at)
    }

    /// One of the fixed questions this file asks a page.
    fn ask(&self, expression: &str) -> Result<Value, String> {
        let answer = self.call(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
        )?;
        Ok(answer["result"]["value"].clone())
    }

    /// The page's address.
    pub fn address(&self) -> Result<String, String> {
        let address = self.ask("location.href")?;
        Ok(address.as_str().unwrap_or_default().to_string())
    }

    /// Event-driven wait for page load, arrival, text, selector, selector state,
    /// URL, function, or network idle. Says whether the condition was met in time.
    pub fn wait(&self, what: Wait, value: &str, timeout: Duration) -> Result<bool, String> {
        self.wait_cancellable(what, value, timeout, None)
    }

    /// Event-driven wait that checks `cancel` at least every ~50ms and returns
    /// `Err("Cancelled.".into())` promptly when cancelled.
    pub fn wait_cancellable(
        &self,
        what: Wait,
        value: &str,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<bool, String> {
        self.wait_cancellable_with_bridge(what, value, timeout, cancel, None)
    }

    /// Event-driven wait with an optional `RendererBridge` for zero-polling
    /// renderer-side `MutationObserver` / navigation watches.
    pub fn wait_cancellable_with_bridge(
        &self,
        what: Wait,
        value: &str,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
        bridge: Option<&gpui_cef::RendererBridge>,
    ) -> Result<bool, String> {
        let until = Instant::now() + timeout;
        if is_cancelled(cancel) {
            return Err("Cancelled.".into());
        }
        match what {
            Wait::Load => self.wait_load_event(until, cancel),
            Wait::Arrival => self.wait_arrival_event(until, cancel),
            Wait::Url => self.wait_url_event(value, until, cancel, bridge),
            Wait::NetworkIdle => self.wait_network_idle(until, cancel),
            Wait::Text | Wait::Selector | Wait::SelectorState(_) => {
                self.wait_dom_watch_or_mutation(what, value, until, cancel, bridge)
            }
            Wait::Function => self
                .wait_for_function(value, &Value::Null, timeout, cancel)
                .map(|(ok, _)| ok),
        }
    }

    /// Waits on `TabState`'s condvar until `loader_id` changes from `before`,
    /// the main frame navigates within its document (the same-document
    /// counter moves from `before_same_document`), `timeout` expires, or
    /// `cancel` is set. Returns whether the page moved.
    pub(crate) fn wait_for_loader_change(
        &self,
        before: &str,
        before_same_document: u64,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<bool, String> {
        if is_cancelled(cancel) {
            return Err("Cancelled.".into());
        }
        let until = Instant::now() + timeout;
        let needs_doc_check = {
            let st = self.lock_state();
            if st.dead {
                return Ok(false);
            }
            if st.loader_id.as_deref().is_some_and(|id| id != before)
                || st.same_document_seq != before_same_document
            {
                return Ok(true);
            }
            st.loader_id.is_none()
        };
        if needs_doc_check && self.document().is_ok_and(|now| now != before) {
            return Ok(true);
        }
        self.wait_state_loop(until, cancel, |st| {
            if st.loader_id.as_deref().is_some_and(|id| id != before)
                || st.same_document_seq != before_same_document
            {
                std::ops::ControlFlow::Break(true)
            } else {
                std::ops::ControlFlow::Continue(Duration::from_millis(100))
            }
        })
    }

    fn wait_state_loop(
        &self,
        until: Instant,
        cancel: Option<&Arc<AtomicBool>>,
        mut step: impl FnMut(&TabState) -> std::ops::ControlFlow<bool, Duration>,
    ) -> Result<bool, String> {
        let (lock, cvar) = &*self.session.state;
        let mut st = super::lock_mutex(lock);
        loop {
            if is_cancelled(cancel) {
                return Err("Cancelled.".into());
            }
            if st.dead {
                return Ok(false);
            }
            let cap = match step(&st) {
                std::ops::ControlFlow::Break(done) => return Ok(done),
                std::ops::ControlFlow::Continue(cap) => cap,
            };
            let Some(rem) = remaining_before(until) else {
                return Ok(false);
            };
            let (guard, _) = cvar
                .wait_timeout(st, rem.min(cap))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st = guard;
        }
    }

    fn wait_state_until(
        &self,
        until: Instant,
        cancel: Option<&Arc<AtomicBool>>,
        mut pred: impl FnMut(&TabState) -> bool,
    ) -> Result<bool, String> {
        let cap = if cancel.is_some() {
            Duration::from_millis(50)
        } else {
            Duration::MAX
        };
        self.wait_state_loop(until, cancel, |st| {
            if pred(st) {
                std::ops::ControlFlow::Break(true)
            } else {
                std::ops::ControlFlow::Continue(cap)
            }
        })
    }

    fn wait_load_event(
        &self,
        until: Instant,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<bool, String> {
        let (initial_seq, needs_initial_check) = {
            let st = self.lock_state();
            if st.dead {
                return Ok(false);
            }
            if !st.loading && st.load_seq > 0 {
                return Ok(true);
            }
            (st.load_seq, st.load_seq == 0)
        };
        if needs_initial_check
            && self
                .ask("document.readyState === 'complete'")
                .ok()
                .and_then(|v| v.as_bool())
                == Some(true)
        {
            return Ok(true);
        }
        self.wait_state_until(until, cancel, |st| !st.loading && st.load_seq > initial_seq)
    }

    fn wait_arrival_event(
        &self,
        until: Instant,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<bool, String> {
        let needs_initial_check = {
            let st = self.lock_state();
            if st.dead {
                return Ok(false);
            }
            if is_arrived(&st) {
                return Ok(true);
            }
            st.load_seq == 0
        };
        if needs_initial_check
            && self
                .ask("location.href !== 'about:blank' && document.readyState === 'complete'")
                .ok()
                .and_then(|v| v.as_bool())
                == Some(true)
        {
            return Ok(true);
        }
        let mut arrived = self.wait_state_until(until, cancel, is_arrived)?;
        // The tab can read as stopped while its document is still being
        // parsed (an early stop from the blank page it opened on): a read then
        // sees only the top of the page. Wait for the whole document.
        while arrived
            && self
                .ask("document.readyState")
                .ok()
                .as_ref()
                .and_then(Value::as_str)
                == Some("loading")
        {
            if is_cancelled(cancel) {
                return Err("Cancelled.".into());
            }
            if remaining_before(until).is_none() {
                arrived = false;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if !arrived {
            let (loading, load_seq, nav_seq, has_url) = {
                let st = self.lock_state();
                (st.loading, st.load_seq, st.nav_seq, st.main_url.is_some())
            };
            let page_says = self
                .ask("location.href !== 'about:blank' && document.readyState === 'complete'")
                .ok();
            log::warn!(
                "agents: arrival wait ran out on {}: loading={loading} load_seq={load_seq} \
                 nav_seq={nav_seq} main_url_known={has_url} page_arrived={page_says:?}",
                self.target
            );
        }
        Ok(arrived)
    }

    fn wait_url_event(
        &self,
        value: &str,
        until: Instant,
        cancel: Option<&Arc<AtomicBool>>,
        bridge: Option<&gpui_cef::RendererBridge>,
    ) -> Result<bool, String> {
        let needs_href_check = {
            let st = self.lock_state();
            if st.dead {
                return Ok(false);
            }
            if st.main_url.as_deref().is_some_and(|u| u.contains(value)) {
                return Ok(true);
            }
            st.main_url.is_none()
        };
        if needs_href_check
            && self
                .ask("location.href")
                .ok()
                .and_then(|v| v.as_str().map(|s| s.contains(value)))
                == Some(true)
        {
            return Ok(true);
        }
        if let Some(b) = bridge {
            if is_cancelled(cancel) {
                return Err("Cancelled.".into());
            }
            let Some(rem) = remaining_before(until) else {
                return Ok(false);
            };
            match b.arm_watch("", json!({ "kind": "url", "url": value }), rem, cancel) {
                Ok(Some(_)) => return Ok(true),
                Ok(None) => return Ok(false),
                Err(e) if e == "Cancelled." => return Err(e),
                Err(_) => {}
            }
        }
        self.wait_state_until(until, cancel, |st| {
            st.main_url.as_deref().is_some_and(|u| u.contains(value))
        })
    }

    fn wait_dom_watch_or_mutation(
        &self,
        what: Wait,
        value: &str,
        until: Instant,
        cancel: Option<&Arc<AtomicBool>>,
        bridge: Option<&gpui_cef::RendererBridge>,
    ) -> Result<bool, String> {
        if let Some(b) = bridge {
            if is_cancelled(cancel) {
                return Err("Cancelled.".into());
            }
            let Some(rem) = remaining_before(until) else {
                return Ok(false);
            };
            let spec = dom_watch_spec(what, value);
            match b.arm_watch("", spec, rem, cancel) {
                Ok(Some(_)) => return Ok(true),
                Ok(None) => return Ok(false),
                Err(e) if e == "Cancelled." => return Err(e),
                Err(_) => {}
            }
        }
        self.wait_dom_mutation(what, value, until, cancel)
    }

    /// Waits until any of `conditions` matches (DOM/URL via `RendererBridge`
    /// and/or `network` URL substring via `TabState`), returning the first hit.
    pub fn wait_watch(
        &self,
        conditions: &[WatchCondition],
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
        bridge: Option<&gpui_cef::RendererBridge>,
    ) -> Result<Option<WatchHit>, String> {
        if conditions.is_empty() {
            return Err("watch requires at least one condition".into());
        }
        if is_cancelled(cancel) {
            return Err("Cancelled.".into());
        }

        let mut dom_entries: Vec<(usize, &WatchCondition, Value)> = Vec::new();
        let mut net_entries: Vec<(usize, &WatchCondition)> = Vec::new();
        for (idx, cond) in conditions.iter().enumerate() {
            if cond.kind == "network" {
                net_entries.push((idx, cond));
            } else {
                let spec = build_dom_watch_spec(cond)?;
                dom_entries.push((idx, cond, spec));
            }
        }

        let until = Instant::now() + timeout;

        if net_entries.is_empty() {
            let b =
                bridge.ok_or_else(|| "renderer bridge unavailable for DOM watch".to_string())?;
            let dom_specs: Vec<Value> = dom_entries.iter().map(|(_, _, s)| s.clone()).collect();
            let spec = json!({ "kind": "any", "conditions": dom_specs });
            return match b.arm_watch("", spec, timeout, cancel)? {
                Some(matched) => Ok(Some(map_dom_watch_hit(&dom_entries, matched))),
                None => Ok(None),
            };
        }

        if dom_entries.is_empty() {
            return wait_network_watch(&self.session.state, &net_entries, until, cancel, None);
        }

        let b = bridge.ok_or_else(|| "renderer bridge unavailable for DOM watch".to_string())?;
        let dom_specs: Vec<Value> = dom_entries.iter().map(|(_, _, s)| s.clone()).collect();
        let spec = json!({ "kind": "any", "conditions": dom_specs });
        let race_cancel = Arc::new(AtomicBool::new(false));

        let (dom_res, net_res) = thread::scope(|s| {
            let net_handle = s.spawn(|| {
                let res = wait_network_watch(
                    &self.session.state,
                    &net_entries,
                    until,
                    cancel,
                    Some(&race_cancel),
                );
                if matches!(res, Ok(Some(_)) | Err(_)) {
                    race_cancel.store(true, Ordering::Release);
                }
                res
            });

            let dom_res = b.arm_watch("", spec, timeout, Some(&race_cancel));
            if matches!(dom_res, Ok(Some(_))) || matches!(&dom_res, Err(e) if e != "Cancelled.") {
                race_cancel.store(true, Ordering::Release);
                self.session.state.1.notify_all();
            }

            let net_res = net_handle
                .join()
                .unwrap_or_else(|_| Err("network watch thread panicked".into()));
            (dom_res, net_res)
        });

        if is_cancelled(cancel) {
            return Err("Cancelled.".into());
        }
        if let Ok(Some(matched)) = dom_res {
            return Ok(Some(map_dom_watch_hit(&dom_entries, matched)));
        }
        if let Ok(Some(hit)) = net_res {
            return Ok(Some(hit));
        }
        if let Err(e) = dom_res {
            if e != "Cancelled." {
                return Err(e);
            }
        }
        if let Err(e) = net_res {
            if e != "Cancelled." {
                return Err(e);
            }
        }
        Ok(None)
    }

    fn wait_network_idle(
        &self,
        until: Instant,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<bool, String> {
        let started = Instant::now();
        self.wait_state_loop(until, cancel, |st| match st.network_idle_from(started) {
            Some(from) => {
                let elapsed = from.elapsed();
                if elapsed >= NETWORK_IDLE_QUIET {
                    return std::ops::ControlFlow::Break(true);
                }
                std::ops::ControlFlow::Continue(
                    (NETWORK_IDLE_QUIET - elapsed).min(Duration::from_millis(50)),
                )
            }
            None => std::ops::ControlFlow::Continue(Duration::from_millis(50)),
        })
    }

    fn wait_dom_mutation(
        &self,
        what: Wait,
        value: &str,
        until: Instant,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<bool, String> {
        let needle = Value::from(value).to_string();
        const MAX_CHUNK_MS: u64 = 200;
        loop {
            if is_cancelled(cancel) {
                return Err("Cancelled.".into());
            }
            let Some(rem) = remaining_before(until) else {
                return Ok(false);
            };
            let chunk_ms = rem.as_millis().min(MAX_CHUNK_MS as u128).max(1) as u64;
            let expr = dom_wait_expression(what, &needle, chunk_ms);
            let cdp_timeout = Duration::from_millis(chunk_ms) + Duration::from_secs(2);
            match self.call_timeout(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "awaitPromise": true,
                    "returnByValue": true,
                }),
                cdp_timeout,
            ) {
                Ok(answer) if answer.get("exceptionDetails").is_none() => {
                    if answer["result"]["value"].as_bool() == Some(true) {
                        return Ok(true);
                    }
                    if Instant::now() >= until {
                        return Ok(false);
                    }
                }
                Err(err) if is_session_dead_error(&err) => return Err(err),
                _ => {
                    if is_cancelled(cancel) {
                        return Err("Cancelled.".into());
                    }
                    if Instant::now() >= until {
                        return Ok(false);
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }

    /// Repeatedly evaluates `expr` (a JS expression or function, optionally async)
    /// with `arg` until it produces a JS-truthy value, returning `(true, value)`
    /// or `(false, Value::Null)` on timeout. Checks `cancel` every ~50ms.
    pub fn wait_for_function(
        &self,
        expr: &str,
        arg: &Value,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<(bool, Value), String> {
        let until = Instant::now() + timeout;
        let arg_json = arg.to_string();
        let js = format!(
            "(async (fnOrExpr, arg) => {{
                const v = typeof fnOrExpr === 'function' ? await fnOrExpr(arg) : await fnOrExpr;
                if (!v) return {{ truthy: false, value: null }};
                try {{
                    return {{ truthy: true, value: JSON.parse(JSON.stringify(v)) }};
                }} catch (_) {{
                    return {{ truthy: true, value: String(v) }};
                }}
            }})(({expr}), {arg_json})"
        );
        loop {
            if is_cancelled(cancel) {
                return Err("Cancelled.".into());
            }
            let Some(rem) = until.checked_duration_since(Instant::now()) else {
                return Ok((false, Value::Null));
            };
            if rem.is_zero() {
                return Ok((false, Value::Null));
            }
            let attempt = rem.min(Duration::from_secs(5));
            match self.call_timeout(
                "Runtime.evaluate",
                user_eval_params(&js, attempt),
                attempt + Duration::from_secs(1),
            ) {
                Ok(answer) => {
                    if answer.get("exceptionDetails").is_none() {
                        let val = &answer["result"]["value"];
                        if val["truthy"].as_bool() == Some(true) {
                            return Ok((true, val["value"].clone()));
                        }
                    }
                }
                Err(err) if is_session_dead_error(&err) => return Err(err),
                Err(err) if is_timeout_error(&err) => {
                    self.stop_runaway_script();
                }
                Err(_) => {}
            }
            if is_cancelled(cancel) {
                return Err("Cancelled.".into());
            }
            let Some(rem) = until.checked_duration_since(Instant::now()) else {
                return Ok((false, Value::Null));
            };
            if rem.is_zero() {
                return Ok((false, Value::Null));
            }
            thread::sleep(rem.min(Duration::from_millis(50)));
        }
    }

    /// The page's text, for reading, with its title and address.
    pub fn read(&self) -> Result<String, String> {
        let page = self.ask(READ_PAGE_JS)?;
        Ok(format_read_output(&page))
    }

    fn capture_screenshot_params(
        &self,
        params: Value,
        opts: &ScreenshotOptions,
    ) -> Result<ScreenshotOutput, Trouble> {
        self.capture_screenshot_params_on(None, params, opts)
    }

    fn capture_screenshot_params_on(
        &self,
        session: Option<&str>,
        mut params: Value,
        opts: &ScreenshotOptions,
    ) -> Result<ScreenshotOutput, Trouble> {
        let is_png = opts.format.eq_ignore_ascii_case("png");
        let format = if is_png { "png" } else { "jpeg" };
        let mime = if is_png { "image/png" } else { "image/jpeg" }.to_string();

        params["format"] = json!(format);
        if !is_png {
            params["quality"] = json!(opts.quality.clamp(1, 100));
        }

        let shot = self.call_on(session, "Page.captureScreenshot", params)?;
        let b64 = shot["data"]
            .as_str()
            .ok_or_else(|| Trouble::Failed("Chromium gave no picture".into()))?;

        if let Some(ref path) = opts.path {
            let raw = BASE64
                .decode(b64)
                .map_err(|e| Trouble::Failed(format!("could not decode screenshot: {e}")))?;
            std::fs::write(path, &raw)
                .map_err(|e| Trouble::Failed(format!("could not write {path}: {e}")))?;
            Ok(ScreenshotOutput {
                data: None,
                mime,
                path: Some(path.clone()),
                bytes: raw.len(),
            })
        } else {
            Ok(ScreenshotOutput {
                data: Some(b64.to_string()),
                mime,
                path: None,
                bytes: b64.len(),
            })
        }
    }

    /// Captures a screenshot of a renderer-tracked node by querying its
    /// bounding rect via renderer `"aim"` and clipping `Page.captureScreenshot`.
    #[allow(clippy::too_many_arguments)]
    pub fn screenshot_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        frame_offset: (f64, f64),
        opts: &ScreenshotOptions,
    ) -> Result<ScreenshotOutput, Trouble> {
        let (_, resp) = renderer_call(
            bridge,
            frame_id,
            "aim",
            &json!({ "node_id": node_id, "force": true }),
            Duration::from_secs(3),
        )?;
        let (left, top, width, height) = parse_renderer_rect(&resp)?;
        let metrics = self.call("Page.getLayoutMetrics", json!({}))?;
        let view = &metrics["cssVisualViewport"];
        let page_x = view["pageX"].as_f64().unwrap_or(0.);
        let page_y = view["pageY"].as_f64().unwrap_or(0.);
        let clip = build_rect_clip(left, top, width, height, frame_offset, page_x, page_y);
        self.capture_screenshot_params(json!({ "clip": clip }), opts)
    }

    /// Captures a screenshot scoped to an optional child CDP `session` (for
    /// OOPIF iframe refs) or the main frame when `session` is `None`.
    pub fn screenshot_with_session(
        &self,
        session: Option<&str>,
        node: Option<i64>,
        opts: &ScreenshotOptions,
    ) -> Result<ScreenshotOutput, Trouble> {
        let session = session.filter(|s| !s.is_empty());
        let mut params = json!({});

        if let Some(node) = node {
            self.middle_of_in(session, node)?;
            let model = self
                .call_on(session, "DOM.getBoxModel", json!({ "backendNodeId": node }))
                .map_err(gone_or_failed)?;
            let border = model["model"]["border"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let at = |index: usize| border.get(index).and_then(Value::as_f64).unwrap_or(0.);
            let metrics = self.call_on(session, "Page.getLayoutMetrics", json!({}))?;
            let view = &metrics["cssVisualViewport"];
            let page_x = view["pageX"].as_f64().unwrap_or(0.);
            let page_y = view["pageY"].as_f64().unwrap_or(0.);
            params["clip"] = build_rect_clip(
                at(0),
                at(1),
                at(2) - at(0),
                at(5) - at(1),
                (0., 0.),
                page_x,
                page_y,
            );
        } else if opts.full_page {
            params["captureBeyondViewport"] = json!(true);
        } else if opts.scale_css {
            let metrics = self.call_on(session, "Page.getLayoutMetrics", json!({}))?;
            let view = &metrics["cssVisualViewport"];
            let x = view["pageX"].as_f64().unwrap_or(0.);
            let y = view["pageY"].as_f64().unwrap_or(0.);
            let width = view["clientWidth"].as_f64().unwrap_or(0.);
            let height = view["clientHeight"].as_f64().unwrap_or(0.);
            if width > 0. && height > 0. {
                params["clip"] = json!({
                    "x": x,
                    "y": y,
                    "width": width,
                    "height": height,
                    "scale": 1,
                });
            }
        }

        self.capture_screenshot_params_on(session, params, opts)
    }

    /// Evaluates a JavaScript expression in the page, awaiting any returned
    /// Promise and returning its JSON value. Script still running past
    /// `timeout` is stopped so the tab stays usable.
    pub fn eval(&self, expression: &str, timeout: Duration) -> Result<Value, Trouble> {
        let res = self.call_timeout(
            "Runtime.evaluate",
            user_eval_params(expression, timeout),
            timeout + USER_EVAL_GRACE,
        );
        self.finish_eval_answer(res, timeout)
    }

    /// Evaluates a JavaScript expression like [`Page::eval`], checking `cancel`
    /// while waiting and aborting promptly with `Trouble::Failed("Cancelled.")`
    /// (stopping runaway JS if needed) when cancellation is signalled.
    pub fn eval_cancellable(
        &self,
        expression: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Value, Trouble> {
        if cancel.load(Ordering::Acquire) {
            return Err(Trouble::Failed("Cancelled.".into()));
        }
        let params = user_eval_params(expression, timeout);
        let total_timeout = timeout + USER_EVAL_GRACE;
        let deadline = Instant::now() + total_timeout;

        let outcome = match &self.session.transport {
            Transport::Ffi(ffi) => {
                let wake_state = Arc::clone(&self.session.state);
                let wake: gpui_cef::devtools::WakeCallback = Arc::new(move || {
                    let _guard = wake_state
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    wake_state.1.notify_all();
                });
                let mut pending =
                    match ffi.start_pipeline(None, &[("Runtime.evaluate", params)], Some(wake)) {
                        Ok(pending) => pending,
                        Err(err) => {
                            if is_session_dead_error(&err) {
                                self.session.mark_dead();
                                evict_if_same(&self.target, self.session.id);
                            }
                            return Err(err.into());
                        }
                    };
                let (lock, cvar) = &*self.session.state;
                let mut st = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                loop {
                    if let Some(res) = pending.try_poll() {
                        drop(st);
                        break EvalWaitOutcome::Completed(
                            res.map(|mut vals| vals.pop().unwrap_or(Value::Null)),
                        );
                    }
                    if cancel.load(Ordering::Acquire) {
                        drop(st);
                        drop(pending);
                        break EvalWaitOutcome::Cancelled;
                    }
                    if st.dead {
                        drop(st);
                        drop(pending);
                        break EvalWaitOutcome::Completed(Err("The tab closed.".into()));
                    }
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        drop(st);
                        drop(pending);
                        break EvalWaitOutcome::TimedOut;
                    };
                    if rem.is_zero() {
                        drop(st);
                        drop(pending);
                        break EvalWaitOutcome::TimedOut;
                    }
                    let (guard, _) = cvar
                        .wait_timeout(st, rem.min(Duration::from_millis(50)))
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st = guard;
                }
            }
            Transport::Pipe(_) => {
                let session = Arc::clone(&self.session);
                let (tx, rx) = mpsc::channel();
                let _ = thread::spawn(move || {
                    let res = session.call_on(None, "Runtime.evaluate", params, total_timeout);
                    let _ = tx.send(res);
                });
                poll_cancellable_rx(&rx, cancel, deadline)
            }
        };

        match outcome {
            EvalWaitOutcome::Completed(res) => {
                if let Err(ref err) = res {
                    if is_session_dead_error(err) {
                        self.session.mark_dead();
                        evict_if_same(&self.target, self.session.id);
                    }
                }
                self.finish_eval_answer(res, timeout)
            }
            EvalWaitOutcome::Cancelled => {
                let _ = self.stop_runaway_script();
                Err(Trouble::Failed("Cancelled.".into()))
            }
            EvalWaitOutcome::TimedOut => {
                let stopped = self.stop_runaway_script();
                Err(Trouble::Failed(eval_overrun_message(timeout, stopped)))
            }
        }
    }

    fn finish_eval_answer(
        &self,
        res: Result<Value, String>,
        timeout: Duration,
    ) -> Result<Value, Trouble> {
        match res {
            Ok(answer) => extract_eval_result(answer),
            Err(err) if is_terminated_error(&err) => {
                Err(Trouble::Failed(eval_overrun_message(timeout, true)))
            }
            Err(err) if is_timeout_error(&err) => {
                let stopped = self.stop_runaway_script();
                Err(Trouble::Failed(eval_overrun_message(timeout, stopped)))
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Called after user JS outlived its client-side deadline. Chromium's
    /// evaluate `timeout` only covers the synchronous part, so a busy loop
    /// after an `await` can still hold the renderer. Terminates execution
    /// only when the main thread is actually busy: on an idle isolate the
    /// termination would instead kill the page's next unrelated script.
    /// A script parked in a JS dialog is waiting on the person, not
    /// spinning, so it is left for the `dialog` tool. Says whether it
    /// terminated anything.
    fn stop_runaway_script(&self) -> bool {
        let pending_dialog = self.lock_state().pending_dialog.is_some();
        decide_stop_runaway_script(
            pending_dialog,
            || {
                self.call_timeout(
                    "Runtime.evaluate",
                    json!({ "expression": "0", "returnByValue": true }),
                    USER_EVAL_PROBE,
                )
            },
            || self.call_timeout("Runtime.terminateExecution", json!({}), ANSWER),
        )
    }

    /// Performs an in-page `window.fetch` with `credentials: 'include'`.
    /// When `save_as` is provided, decodes the response body directly to disk.
    pub fn fetch(
        &self,
        url: &str,
        method: &str,
        headers: &Value,
        body: Option<&str>,
        save_as: Option<&str>,
    ) -> Result<Value, Trouble> {
        let url_js = Value::from(url).to_string();
        let method_js = Value::from(method).to_string();
        let headers_js = if headers.is_object() {
            headers.to_string()
        } else {
            "{}".to_string()
        };
        let body_js = match body {
            Some(b) => Value::from(b).to_string(),
            None => "undefined".to_string(),
        };
        let as_binary = save_as.is_some();

        let expression = format!(
            "(async () => {{
                const opts = {{
                    method: {method_js},
                    headers: {headers_js},
                    credentials: 'include'
                }};
                const reqBody = {body_js};
                if (reqBody !== undefined && opts.method.toUpperCase() !== 'GET' && opts.method.toUpperCase() !== 'HEAD') {{
                    opts.body = reqBody;
                }}
                const resp = await window.fetch({url_js}, opts);
                const content_type = resp.headers.get('content-type') || '';
                if ({as_binary}) {{
                    const buf = new Uint8Array(await resp.arrayBuffer());
                    let bin = '';
                    const chunk = 8192;
                    for (let i = 0; i < buf.length; i += chunk) {{
                        bin += String.fromCharCode.apply(null, buf.subarray(i, i + chunk));
                    }}
                    return {{
                        status: resp.status,
                        ok: resp.ok,
                        url: resp.url,
                        content_type,
                        b64: btoa(bin)
                    }};
                }}
                const text = await resp.text();
                return {{
                    status: resp.status,
                    ok: resp.ok,
                    url: resp.url,
                    content_type,
                    body: text
                }};
            }})()"
        );

        let result = self.eval(&expression, Duration::from_secs(30))?;

        if let Some(path) = save_as {
            let b64 = result["b64"].as_str().unwrap_or_default();
            let raw = BASE64
                .decode(b64)
                .map_err(|e| Trouble::Failed(format!("could not decode fetched body: {e}")))?;
            std::fs::write(path, &raw)
                .map_err(|e| Trouble::Failed(format!("could not write {path}: {e}")))?;
            Ok(json!({
                "status": result["status"],
                "ok": result["ok"],
                "url": result["url"],
                "content_type": result["content_type"],
                "path": path,
                "bytes": raw.len(),
            }))
        } else {
            Ok(result)
        }
    }

    /// Executes a batch of in-page `window.fetch` requests using a bounded
    /// `Promise.all` worker pool (`concurrency` clamped to `1..=16`).
    pub fn fetch_all(
        &self,
        requests: &[FetchRequest],
        concurrency: usize,
    ) -> Result<Vec<Value>, Trouble> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let limit = concurrency.clamp(1, 16);
        let reqs_json: Vec<Value> = requests
            .iter()
            .map(|r| {
                let headers = if r.headers.is_object() {
                    r.headers.clone()
                } else {
                    json!({})
                };
                json!({
                    "url": r.url,
                    "method": r.method,
                    "headers": headers,
                    "body": r.body,
                })
            })
            .collect();
        let reqs_literal = Value::Array(reqs_json).to_string();
        let expression = format!(
            "(async () => {{
                const reqs = {reqs_literal};
                const limit = {limit};
                const results = new Array(reqs.length);
                let next = 0;
                async function worker() {{
                    while (next < reqs.length) {{
                        const idx = next++;
                        const r = reqs[idx];
                        try {{
                            const opts = {{
                                method: r.method || 'GET',
                                headers: (r.headers && typeof r.headers === 'object') ? r.headers : {{}},
                                credentials: 'include'
                            }};
                            const m = String(opts.method).toUpperCase();
                            if (r.body !== null && r.body !== undefined && m !== 'GET' && m !== 'HEAD') {{
                                opts.body = r.body;
                            }}
                            const resp = await window.fetch(r.url, opts);
                            const content_type = resp.headers.get('content-type') || '';
                            const body = await resp.text();
                            results[idx] = {{
                                index: idx,
                                status: resp.status,
                                ok: resp.ok,
                                url: resp.url,
                                content_type,
                                body
                            }};
                        }} catch (err) {{
                            results[idx] = {{
                                index: idx,
                                status: 0,
                                ok: false,
                                url: r.url,
                                content_type: '',
                                body: '',
                                error: String(err && err.message ? err.message : err)
                            }};
                        }}
                    }}
                }}
                const workers = [];
                const n = Math.min(limit, reqs.length);
                for (let i = 0; i < n; i++) workers.push(worker());
                await Promise.all(workers);
                return results;
            }})()"
        );

        let result = self.eval(&expression, Duration::from_secs(60))?;
        match result {
            Value::Array(arr) => Ok(arr),
            other => Err(Trouble::Failed(format!(
                "fetch_all expected array result, got {other}"
            ))),
        }
    }

    /// Returns up to `limit` most recent network log entries, optionally
    /// clearing the buffer.
    pub fn network_logs(&self, clear: bool, limit: usize) -> Vec<Value> {
        let mut st = self.lock_state();
        let len = st.network_logs.len();
        let skip = len.saturating_sub(limit);
        let out: Vec<Value> = st.network_logs.iter().skip(skip).cloned().collect();
        if clear {
            st.network_logs.clear();
        }
        out
    }

    /// Returns up to `limit` most recently observed JSON/GraphQL API endpoints.
    pub fn api_endpoints(&self, filter: Option<&str>, limit: usize) -> Vec<Value> {
        let st = self.lock_state();
        st.api_index.list(filter, limit)
    }

    /// Accepts or dismisses an open JavaScript dialog (`alert`, `confirm`,
    /// `prompt`, or `beforeunload`).
    pub fn handle_dialog(&self, accept: bool, prompt_text: Option<&str>) -> Result<Value, Trouble> {
        let mut params = json!({ "accept": accept });
        if let Some(text) = prompt_text {
            params["promptText"] = json!(text);
        }
        self.call("Page.handleJavaScriptDialog", params)?;
        {
            let mut st = self.lock_state();
            st.pending_dialog = None;
            self.session.state.1.notify_all();
        }
        Ok(json!({ "handled": true, "accept": accept }))
    }

    /// Returns metadata for the currently open JavaScript dialog, if any.
    pub fn pending_dialog(&self) -> Option<Value> {
        self.lock_state().pending_dialog.clone()
    }

    /// Takes the most recently intercepted file chooser metadata, if any.
    pub fn take_last_file_chooser(&self) -> Option<PendingFileChooser> {
        self.lock_state().last_file_chooser.take()
    }

    /// Attaches local files to a CDP backend `<input type="file">` node.
    pub fn upload_files_to_node(
        &self,
        child_session: Option<&str>,
        backend_node_id: i64,
        files: &[String],
    ) -> Result<(), Trouble> {
        self.call_on(
            child_session,
            "DOM.setFileInputFiles",
            json!({
                "backendNodeId": backend_node_id,
                "files": files,
            }),
        )
        .map_err(gone_or_failed)?;
        Ok(())
    }

    /// Attaches local files to a renderer-tracked `<input type="file">` node by
    /// temporarily marking it with `data-orbit-upload`, resolving its CDP
    /// `objectId` across open Shadow DOMs, and calling `DOM.setFileInputFiles`.
    pub fn upload_files_to_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        files: &[String],
    ) -> Result<(), Trouble> {
        let seq = NEXT_UPLOAD_TOKEN.fetch_add(1, Ordering::Relaxed);
        let token = format!("orbit-upload-{node_id}-{seq}");
        let (payload, _) = renderer_call(
            bridge,
            frame_id,
            "mark_file_input",
            &json!({ "node_id": node_id, "token": token }),
            Duration::from_secs(3),
        )?;

        let child_session = if frame_id != "main" && !frame_id.is_empty() && !payload.is_main {
            self.resolve_oopif_session(frame_id, &payload.url)
        } else {
            None
        };

        let token_js = Value::from(token.as_str()).to_string();
        let find_expr = format!(
            "(() => {{
                const token = {token_js};
                const seen = new Set();
                function search(root) {{
                    if (!root || seen.has(root)) return null;
                    seen.add(root);
                    try {{
                        const stack = [root];
                        while (stack.length > 0) {{
                            const cur = stack.pop();
                            if (!cur) continue;
                            if (cur.nodeType === 1) {{
                                if (typeof cur.getAttribute === 'function' && cur.getAttribute('data-orbit-upload') === token) {{
                                    return cur;
                                }}
                                if (cur.shadowRoot) {{
                                    const found = search(cur.shadowRoot);
                                    if (found) return found;
                                }}
                                if (cur.tagName === 'IFRAME' || cur.tagName === 'FRAME') {{
                                    try {{
                                        if (cur.contentDocument) {{
                                            const found = search(cur.contentDocument);
                                            if (found) return found;
                                        }}
                                    }} catch (_) {{}}
                                }}
                            }}
                            const children = cur.children || cur.childNodes;
                            if (children) {{
                                for (let i = children.length - 1; i >= 0; i--) {{
                                    stack.push(children[i]);
                                }}
                            }}
                        }}
                    }} catch (_) {{}}
                    return null;
                }}
                return search(document);
            }})()"
        );

        let eval_res = self.call_on(
            child_session.as_deref(),
            "Runtime.evaluate",
            json!({
                "expression": find_expr,
                "returnByValue": false,
            }),
        );

        // Always remove the temporary marker attribute before returning.
        let unmark_params = json!({ "node_id": node_id }).to_string();
        let _ = bridge.request_frame(
            frame_id,
            "unmark_file_input",
            &unmark_params,
            Duration::from_secs(2),
        );

        let answer = eval_res?;
        if let Some(thrown) = answer.get("exceptionDetails") {
            let why = thrown["exception"]["description"]
                .as_str()
                .or(thrown["text"].as_str())
                .unwrap_or("failed to locate file input");
            return Err(Trouble::Failed(why.to_string()));
        }
        let object_id = answer["result"]["objectId"]
            .as_str()
            .map(str::to_string)
            .ok_or(Trouble::Gone)?;

        let set_res = self
            .call_on(
                child_session.as_deref(),
                "DOM.setFileInputFiles",
                json!({
                    "objectId": object_id,
                    "files": files,
                }),
            )
            .map_err(gone_or_failed);

        let _ = self.call_on(
            child_session.as_deref(),
            "Runtime.releaseObject",
            json!({ "objectId": object_id }),
        );

        set_res.map(|_| ())
    }

    /// Attaches local files to the most recently intercepted file chooser.
    pub fn upload_files_to_last_chooser(&self, files: &[String]) -> Result<(), Trouble> {
        let Some(chooser) = self.take_last_file_chooser() else {
            return Err(Trouble::Failed(
                "No intercepted file chooser is pending. Click an upload button first or pass \
                 `ref` to an <input type=\"file\">."
                    .into(),
            ));
        };
        let Some(backend_node_id) = chooser.backend_node_id else {
            return Err(Trouble::Failed(
                "The intercepted file chooser did not report a file input element. Pass `ref` \
                 to the <input type=\"file\"> instead."
                    .into(),
            ));
        };
        self.upload_files_to_node(None, backend_node_id, files)
    }

    /// Executes a controlled raw CDP command against this page target after
    /// validating `method` with [`is_cdp_method_allowed`].
    pub fn cdp_raw(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Trouble> {
        is_cdp_method_allowed(method).map_err(Trouble::Failed)?;
        if cdp_call_leaves_state(method) {
            self.with_state(|st| st.raw_state = true);
        }
        self.call_timeout(method, params, timeout)
            .map_err(Trouble::Failed)
    }

    /// Returns cookies visible to this page (optionally filtered to `urls`).
    pub fn get_cookies(&self, urls: Option<&[String]>) -> Result<Vec<Value>, Trouble> {
        let params = match urls {
            Some(list) if !list.is_empty() => json!({ "urls": list }),
            _ => json!({}),
        };
        let res = self.call("Network.getCookies", params)?;
        Ok(res["cookies"].as_array().cloned().unwrap_or_default())
    }

    /// Sets one or more cookies via `Network.setCookies`.
    pub fn set_cookies(&self, cookies: &[Value]) -> Result<(), Trouble> {
        self.call("Network.setCookies", json!({ "cookies": cookies }))?;
        Ok(())
    }

    /// Deletes cookies matching `name` and optional `url`, `domain`, `path`.
    pub fn delete_cookies(
        &self,
        name: &str,
        url: Option<&str>,
        domain: Option<&str>,
        path: Option<&str>,
    ) -> Result<(), Trouble> {
        let mut params = json!({ "name": name });
        if let Some(u) = url.filter(|s| !s.is_empty()) {
            params["url"] = json!(u);
        }
        if let Some(d) = domain.filter(|s| !s.is_empty()) {
            params["domain"] = json!(d);
        }
        if let Some(p) = path.filter(|s| !s.is_empty()) {
            params["path"] = json!(p);
        }
        self.call("Network.deleteCookies", params)?;
        Ok(())
    }

    /// Clears all browser cookies in the current profile/context.
    pub fn clear_cookies(&self) -> Result<(), Trouble> {
        self.call("Network.clearBrowserCookies", json!({}))?;
        Ok(())
    }

    /// Exports cookies and current-origin `localStorage` in Playwright-compatible
    /// `storageState` JSON format.
    pub fn export_storage_state(&self) -> Result<Value, Trouble> {
        let cookies = self.get_cookies(None)?;
        let ls = self
            .ask(
                "(() => {
                    const origin = location.origin || '';
                    const items = [];
                    try {
                        for (let i = 0; i < localStorage.length; i++) {
                            const name = localStorage.key(i);
                            if (name !== null) {
                                items.push({ name, value: localStorage.getItem(name) ?? '' });
                            }
                        }
                    } catch (_) {}
                    return { origin, localStorage: items };
                })()",
            )
            .unwrap_or_else(|_| json!({ "origin": "", "localStorage": [] }));
        let origin = ls["origin"].as_str().unwrap_or_default();
        let origins = if !origin.is_empty() && origin != "null" {
            vec![json!({
                "origin": origin,
                "localStorage": ls["localStorage"].as_array().cloned().unwrap_or_default(),
            })]
        } else {
            Vec::new()
        };
        Ok(json!({
            "cookies": cookies,
            "origins": origins,
        }))
    }

    /// Imports cookies and matching current-origin `localStorage` entries from a
    /// `storageState` JSON payload.
    pub fn import_storage_state(&self, state: &Value) -> Result<Value, Trouble> {
        let cookies_set = match state["cookies"].as_array() {
            Some(cookies) if !cookies.is_empty() => {
                self.set_cookies(cookies)?;
                cookies.len()
            }
            _ => 0,
        };
        let local_storage_set = match state["origins"].as_array() {
            Some(origins) if !origins.is_empty() => self.import_origin_local_storage(origins),
            _ => 0,
        };
        Ok(json!({
            "cookies_set": cookies_set,
            "local_storage_set": local_storage_set,
        }))
    }

    fn import_origin_local_storage(&self, origins: &[Value]) -> usize {
        let current_origin = self
            .ask("location.origin || ''")
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if current_origin.is_empty() || current_origin == "null" {
            return 0;
        }
        let pairs = collect_origin_storage_pairs(origins, &current_origin);
        if pairs.is_empty() {
            return 0;
        }
        let pairs_json = Value::Array(pairs).to_string();
        let expr = format!(
            "(() => {{
                const items = {pairs_json};
                let count = 0;
                for (const item of items) {{
                    try {{
                        localStorage.setItem(item.name, item.value);
                        count++;
                    }} catch (_) {{}}
                }}
                return count;
            }})()"
        );
        self.ask(&expr).ok().and_then(|v| v.as_u64()).unwrap_or(0) as usize
    }

    /// Renders the current page to PDF bytes via CDP `Page.printToPDF`.
    pub fn print_to_pdf_cdp(
        &self,
        landscape: bool,
        print_background: bool,
        scale: f64,
    ) -> Result<Vec<u8>, Trouble> {
        let clamped_scale = if scale.is_finite() {
            scale.clamp(0.1, 2.0)
        } else {
            1.0
        };
        let res = self.call_timeout(
            "Page.printToPDF",
            json!({
                "landscape": landscape,
                "printBackground": print_background,
                "scale": clamped_scale,
            }),
            Duration::from_secs(30),
        )?;
        let b64 = res["data"]
            .as_str()
            .ok_or_else(|| Trouble::Failed("Page.printToPDF returned no data".into()))?;
        BASE64
            .decode(b64)
            .map_err(|e| Trouble::Failed(format!("could not decode PDF data: {e}")))
    }

    /// Fetches the response body for a captured `request_id` via
    /// `Network.getResponseBody`.
    pub fn network_response_body(&self, request_id: &str) -> Result<Value, Trouble> {
        let res = self.call(
            "Network.getResponseBody",
            json!({ "requestId": request_id }),
        )?;
        Ok(json!({
            "request_id": request_id,
            "body": res["body"],
            "base64_encoded": res["base64Encoded"].as_bool().unwrap_or(false),
        }))
    }

    /// Exports captured `network_logs` as a standard HAR 1.2 JSON object.
    pub fn export_har(&self) -> Value {
        let logs: Vec<Value> = {
            let st = self.lock_state();
            st.network_logs.iter().cloned().collect()
        };
        build_har_from_logs(&logs)
    }

    /// Blocks network requests matching any URL pattern in `urls` via
    /// `Network.setBlockedURLs`.
    pub fn set_blocked_urls(&self, urls: &[String]) -> Result<(), Trouble> {
        self.call("Network.setBlockedURLs", json!({ "urls": urls }))?;
        self.with_state(|st| st.blocks_urls = !urls.is_empty());
        Ok(())
    }

    /// Installs request interception mock rules via CDP `Fetch.enable` and
    /// stores them in `TabState` for the background event pump to fulfill.
    pub fn set_mock_rules(&self, rules: Vec<MockRule>) -> Result<(), Trouble> {
        let empty = rules.is_empty();
        {
            let mut st = self.lock_state();
            st.mock_rules = rules;
        }
        if empty {
            let _ = self.call("Fetch.disable", json!({}));
        } else {
            self.call(
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "*" }] }),
            )?;
        }
        Ok(())
    }

    /// Clears all URL block patterns and mock interception rules, disabling
    /// CDP `Fetch` interception.
    pub fn clear_network_rules(&self) -> Result<(), Trouble> {
        {
            let mut st = self.lock_state();
            st.mock_rules.clear();
        }
        let _ = self.call("Fetch.disable", json!({}));
        self.call("Network.setBlockedURLs", json!({ "urls": [] }))?;
        self.with_state(|st| st.blocks_urls = false);
        Ok(())
    }

    /// Resolves a semantic locator (`text=...`, `role:...`, `css:...`,
    /// `href:...`) directly in the renderer via `opLocate` (`"locate"`).
    pub fn locate_in_renderer(
        &self,
        bridge: &gpui_cef::RendererBridge,
        locator: &str,
        nth: Option<usize>,
        strict: bool,
    ) -> Result<Value, Trouble> {
        let mut params = json!({
            "locator": locator,
            "strict": strict,
        });
        if let Some(index) = nth {
            params["nth"] = json!(index);
        }
        let params_json = params.to_string();
        let payload = bridge
            .request_frame("", "locate", &params_json, Duration::from_secs(3))
            .map_err(Trouble::Failed)?;
        let mut resp = parse_renderer_json(&payload.bytes)?;
        if resp["ok"].as_bool() == Some(true)
            && !payload.frame_id.is_empty()
            && resp["frame_id"].as_str() == Some("main")
        {
            resp["frame_id"] = json!(payload.frame_id);
        }
        Ok(resp)
    }

    /// Fallback locator for Closed Shadow DOMs using CDP
    /// `DOM.getDocument({ depth: -1, pierce: true })`. Walks `shadowRoots` and
    /// `children` to find a matching `css:` (tag/id/class) or `text=` element
    /// and returns its `backendNodeId`.
    pub fn locate_via_cdp_pierce(&self, locator: &str) -> Result<Option<i64>, Trouble> {
        let _ = self.call("DOM.enable", json!({}));
        let doc = self.call("DOM.getDocument", json!({ "depth": -1, "pierce": true }))?;
        Ok(find_pierced_node(&doc["root"], locator))
    }
}

/// Element visibility/attachment state for [`Wait::SelectorState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectorState {
    Attached,
    Visible,
    Hidden,
    Detached,
}

/// What `wait` waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Load,
    /// Loaded, somewhere other than the empty page a tab starts on.
    Arrival,
    Text,
    Url,
    Selector,
    SelectorState(SelectorState),
    Function,
    NetworkIdle,
}

fn parse_renderer_json(bytes: &[u8]) -> Result<Value, Trouble> {
    serde_json::from_slice::<Value>(bytes)
        .map_err(|e| Trouble::Failed(format!("invalid renderer response: {e}")))
}

fn renderer_trouble(resp: &Value, default_msg: &str) -> Trouble {
    if resp["gone"].as_bool() == Some(true) || resp["error"].as_str() == Some("stale_ref") {
        return Trouble::Gone;
    }
    if let Some(cover) = resp["covered"].as_str() {
        return Trouble::Covered(cover.to_string());
    }
    let msg = resp["error"].as_str().unwrap_or(default_msg);
    Trouble::Failed(msg.to_string())
}

fn modifiers_bitmask(modifiers: &[String]) -> i64 {
    let mut held = 0;
    for modifier in modifiers {
        held |= match modifier.to_ascii_lowercase().as_str() {
            "alt" | "option" | "opt" => 1,
            "control" | "ctrl" => 2,
            "meta" | "command" | "cmd" => 4,
            "shift" => 8,
            _ => 0,
        };
    }
    held
}

fn button_bitmask(button: &str) -> i64 {
    match button {
        "left" => 1,
        "right" => 2,
        "middle" => 4,
        _ => 1,
    }
}

fn interpolate_drag_points(start: (f64, f64), end: (f64, f64), steps: usize) -> Vec<(f64, f64)> {
    let steps = steps.clamp(1, 50);
    (1..=steps)
        .map(|i| {
            let t = i as f64 / steps as f64;
            (
                start.0 + (end.0 - start.0) * t,
                start.1 + (end.1 - start.1) * t,
            )
        })
        .collect()
}

fn normalize_modifier(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "control" | "ctrl" => "control".to_string(),
        // Orbit only runs on macOS, where ControlOrMeta means Command
        // (Playwright semantics).
        "controlormeta" | "ctrlormeta" => "meta".to_string(),
        "shift" => "shift".to_string(),
        "alt" | "option" | "opt" => "alt".to_string(),
        "meta" | "command" | "cmd" => "meta".to_string(),
        other => other.to_string(),
    }
}

/// Expands a key combo string such as `"Shift+ArrowDown"`, `"Control+a"`, or
/// `"ControlOrMeta+a"` into `(key, modifiers)`, merging any `extra_modifiers`.
/// Bare `"+"` stays `"+"`; `"ControlOrMeta"` becomes `"meta"` because Orbit
/// only runs on macOS.
pub fn parse_key_combo(raw_key: &str, extra_modifiers: &[String]) -> (String, Vec<String>) {
    let mut modifiers: Vec<String> = Vec::new();
    let mut push_mod = |m: &str| {
        let norm = normalize_modifier(m);
        if !norm.is_empty() && !modifiers.iter().any(|existing| existing == &norm) {
            modifiers.push(norm);
        }
    };

    let key = if raw_key == "+" {
        "+".to_string()
    } else if let Some(prefix) = raw_key.strip_suffix("++") {
        for part in prefix.split('+') {
            push_mod(part);
        }
        "+".to_string()
    } else if raw_key.contains('+') {
        let parts: Vec<&str> = raw_key.split('+').collect();
        for part in &parts[..parts.len() - 1] {
            push_mod(part);
        }
        parts[parts.len() - 1].to_string()
    } else {
        raw_key.to_string()
    };

    for m in extra_modifiers {
        push_mod(m);
    }
    (key, modifiers)
}

/// Names a pressed combo for replies, such as `"Meta+A"` or `"Shift+ArrowDown"`.
pub fn describe_key_combo(key: &str, modifiers: &[String]) -> String {
    let mut parts: Vec<String> = modifiers
        .iter()
        .map(|m| match m.as_str() {
            "control" => "Control".to_string(),
            "alt" => "Alt".to_string(),
            "meta" => "Meta".to_string(),
            "shift" => "Shift".to_string(),
            other => other.to_string(),
        })
        .collect();
    let mut chars = key.chars();
    let key = match (chars.next(), chars.next()) {
        (Some(c), None) if !modifiers.is_empty() && c.is_ascii_alphabetic() => {
            c.to_ascii_uppercase().to_string()
        }
        _ => key.to_string(),
    };
    parts.push(key);
    parts.join("+")
}

/// macOS key bindings from Playwright's `macEditingCommands` table, one per
/// line: `Shift+Control+Alt+Meta+<code>` (in that modifier order), then its
/// commands, separated by spaces.
const MAC_EDITING_COMMANDS: &str = "
Backspace deleteBackward:
Enter insertNewline:
NumpadEnter insertNewline:
Escape cancelOperation:
ArrowUp moveUp:
ArrowDown moveDown:
ArrowLeft moveLeft:
ArrowRight moveRight:
F5 complete:
Delete deleteForward:
Home scrollToBeginningOfDocument:
End scrollToEndOfDocument:
PageUp scrollPageUp:
PageDown scrollPageDown:
Shift+Backspace deleteBackward:
Shift+Enter insertNewline:
Shift+NumpadEnter insertNewline:
Shift+Escape cancelOperation:
Shift+ArrowUp moveUpAndModifySelection:
Shift+ArrowDown moveDownAndModifySelection:
Shift+ArrowLeft moveLeftAndModifySelection:
Shift+ArrowRight moveRightAndModifySelection:
Shift+F5 complete:
Shift+Delete deleteForward:
Shift+Home moveToBeginningOfDocumentAndModifySelection:
Shift+End moveToEndOfDocumentAndModifySelection:
Shift+PageUp pageUpAndModifySelection:
Shift+PageDown pageDownAndModifySelection:
Shift+Numpad5 delete:
Control+Tab selectNextKeyView:
Control+Enter insertLineBreak:
Control+NumpadEnter insertLineBreak:
Control+Quote insertSingleQuoteIgnoringSubstitution:
Control+KeyA moveToBeginningOfParagraph:
Control+KeyB moveBackward:
Control+KeyD deleteForward:
Control+KeyE moveToEndOfParagraph:
Control+KeyF moveForward:
Control+KeyH deleteBackward:
Control+KeyK deleteToEndOfParagraph:
Control+KeyL centerSelectionInVisibleArea:
Control+KeyN moveDown:
Control+KeyO insertNewlineIgnoringFieldEditor: moveBackward:
Control+KeyP moveUp:
Control+KeyT transpose:
Control+KeyV pageDown:
Control+KeyY yank:
Control+Backspace deleteBackwardByDecomposingPreviousCharacter:
Control+ArrowUp scrollPageUp:
Control+ArrowDown scrollPageDown:
Control+ArrowLeft moveToLeftEndOfLine:
Control+ArrowRight moveToRightEndOfLine:
Shift+Control+Enter insertLineBreak:
Shift+Control+NumpadEnter insertLineBreak:
Shift+Control+Tab selectPreviousKeyView:
Shift+Control+Quote insertDoubleQuoteIgnoringSubstitution:
Shift+Control+KeyA moveToBeginningOfParagraphAndModifySelection:
Shift+Control+KeyB moveBackwardAndModifySelection:
Shift+Control+KeyE moveToEndOfParagraphAndModifySelection:
Shift+Control+KeyF moveForwardAndModifySelection:
Shift+Control+KeyN moveDownAndModifySelection:
Shift+Control+KeyP moveUpAndModifySelection:
Shift+Control+KeyV pageDownAndModifySelection:
Shift+Control+Backspace deleteBackwardByDecomposingPreviousCharacter:
Shift+Control+ArrowUp scrollPageUp:
Shift+Control+ArrowDown scrollPageDown:
Shift+Control+ArrowLeft moveToLeftEndOfLineAndModifySelection:
Shift+Control+ArrowRight moveToRightEndOfLineAndModifySelection:
Alt+Backspace deleteWordBackward:
Alt+Enter insertNewlineIgnoringFieldEditor:
Alt+NumpadEnter insertNewlineIgnoringFieldEditor:
Alt+Escape complete:
Alt+ArrowUp moveBackward: moveToBeginningOfParagraph:
Alt+ArrowDown moveForward: moveToEndOfParagraph:
Alt+ArrowLeft moveWordLeft:
Alt+ArrowRight moveWordRight:
Alt+Delete deleteWordForward:
Alt+PageUp pageUp:
Alt+PageDown pageDown:
Shift+Alt+Backspace deleteWordBackward:
Shift+Alt+Enter insertNewlineIgnoringFieldEditor:
Shift+Alt+NumpadEnter insertNewlineIgnoringFieldEditor:
Shift+Alt+Escape complete:
Shift+Alt+ArrowUp moveParagraphBackwardAndModifySelection:
Shift+Alt+ArrowDown moveParagraphForwardAndModifySelection:
Shift+Alt+ArrowLeft moveWordLeftAndModifySelection:
Shift+Alt+ArrowRight moveWordRightAndModifySelection:
Shift+Alt+Delete deleteWordForward:
Shift+Alt+PageUp pageUp:
Shift+Alt+PageDown pageDown:
Control+Alt+KeyB moveWordBackward:
Control+Alt+KeyF moveWordForward:
Control+Alt+Backspace deleteWordBackward:
Shift+Control+Alt+KeyB moveWordBackwardAndModifySelection:
Shift+Control+Alt+KeyF moveWordForwardAndModifySelection:
Shift+Control+Alt+Backspace deleteWordBackward:
Meta+NumpadSubtract cancel:
Meta+Backspace deleteToBeginningOfLine:
Meta+ArrowUp moveToBeginningOfDocument:
Meta+ArrowDown moveToEndOfDocument:
Meta+ArrowLeft moveToLeftEndOfLine:
Meta+ArrowRight moveToRightEndOfLine:
Shift+Meta+NumpadSubtract cancel:
Shift+Meta+Backspace deleteToBeginningOfLine:
Shift+Meta+ArrowUp moveToBeginningOfDocumentAndModifySelection:
Shift+Meta+ArrowDown moveToEndOfDocumentAndModifySelection:
Shift+Meta+ArrowLeft moveToLeftEndOfLineAndModifySelection:
Shift+Meta+ArrowRight moveToRightEndOfLineAndModifySelection:
Meta+KeyA selectAll:
Meta+KeyC copy:
Meta+KeyX cut:
Meta+KeyV paste:
Meta+KeyZ undo:
Shift+Meta+KeyZ redo:
";

/// The editing commands for `Input.dispatchKeyEvent`'s `commands` field when
/// `code` is pressed with the `held` modifier bitmask, as Playwright sends them:
/// `insert*` commands are dropped (the key's text already inserts) and the
/// trailing `:` is trimmed.
fn mac_editing_commands(code: &str, held: i64) -> Vec<&'static str> {
    let mut shortcut = String::new();
    for (bit, name) in [(8, "Shift+"), (2, "Control+"), (1, "Alt+"), (4, "Meta+")] {
        if held & bit != 0 {
            shortcut.push_str(name);
        }
    }
    shortcut.push_str(code);
    MAC_EDITING_COMMANDS
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some(shortcut.as_str())).then_some(fields)
        })
        .into_iter()
        .flatten()
        .filter(|command| !command.starts_with("insert"))
        .map(|command| command.trim_end_matches(':'))
        .collect()
}

fn parse_renderer_rect(resp: &Value) -> Result<(f64, f64, f64, f64), Trouble> {
    let rect = &resp["rect"];
    let left = rect["left"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing rect.left".into()))?;
    let top = rect["top"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing rect.top".into()))?;
    let width = rect["width"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing rect.width".into()))?;
    let height = rect["height"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing rect.height".into()))?;
    Ok((left, top, width, height))
}

fn build_rect_clip(
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    frame_offset: (f64, f64),
    page_x: f64,
    page_y: f64,
) -> Value {
    json!({
        "x": left + frame_offset.0 + page_x,
        "y": top + frame_offset.1 + page_y,
        "width": width.max(1.0),
        "height": height.max(1.0),
        "scale": 1,
    })
}

/// Extra client-side wait past a user eval's `timeout_ms`, so Chromium's own
/// termination of a synchronous overrun answers first.
const USER_EVAL_GRACE: Duration = Duration::from_millis(500);
/// How long `stop_runaway_script` waits to see whether the page is idle.
const USER_EVAL_PROBE: Duration = Duration::from_millis(300);

enum EvalWaitOutcome {
    Completed(Result<Value, String>),
    Cancelled,
    TimedOut,
}

fn poll_cancellable_rx(
    rx: &mpsc::Receiver<Result<Value, String>>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> EvalWaitOutcome {
    loop {
        if cancel.load(Ordering::Acquire) {
            return EvalWaitOutcome::Cancelled;
        }
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return EvalWaitOutcome::TimedOut;
        };
        if rem.is_zero() {
            return EvalWaitOutcome::TimedOut;
        }
        match rx.recv_timeout(rem.min(Duration::from_millis(50))) {
            Ok(res) => return EvalWaitOutcome::Completed(res),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return EvalWaitOutcome::Completed(Err("The tab closed.".into()));
            }
        }
    }
}

/// `Runtime.evaluate` params for user-supplied JS. `timeout` makes V8
/// terminate synchronous execution that runs past it.
fn user_eval_params(expression: &str, timeout: Duration) -> Value {
    json!({
        "expression": expression,
        "awaitPromise": true,
        "returnByValue": true,
        "timeout": u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX).max(1),
    })
}

/// V8 answers this when evaluate's `timeout` (or `terminateExecution`)
/// stopped the script.
fn is_terminated_error(message: &str) -> bool {
    message.contains("Execution was terminated")
}

/// The DevTools transport's client-side deadline error (`"{method} timed out"`).
fn is_timeout_error(message: &str) -> bool {
    message.ends_with("timed out")
}

fn decide_stop_runaway_script(
    pending_dialog: bool,
    probe: impl FnOnce() -> Result<Value, String>,
    terminate: impl FnOnce() -> Result<Value, String>,
) -> bool {
    if pending_dialog {
        return false;
    }
    let Err(err) = probe() else {
        return false;
    };
    if !is_timeout_error(&err) || is_session_dead_error(&err) {
        return false;
    }
    terminate().is_ok()
}

fn eval_overrun_message(timeout: Duration, stopped: bool) -> String {
    let ms = timeout.as_millis();
    if stopped {
        format!(
            "The script was stopped because it ran past timeout_ms ({ms} ms). \
             The tab is usable again."
        )
    } else {
        format!(
            "The script did not finish within timeout_ms ({ms} ms). It was left alone \
             because it is waiting (on a Promise or an open dialog), not running."
        )
    }
}

fn extract_eval_result(answer: Value) -> Result<Value, Trouble> {
    if let Some(thrown) = answer.get("exceptionDetails") {
        let why = thrown["exception"]["description"]
            .as_str()
            .or(thrown["text"].as_str())
            .unwrap_or("the page refused");
        return Err(Trouble::Failed(why.to_string()));
    }
    Ok(answer["result"]["value"].clone())
}

fn is_session_dead_error(message: &str) -> bool {
    const DEAD_SIGNS: &[&str] = &[
        "the page went away",
        "Session with given id not found",
        "Target closed",
        "Connection closed",
        "Broken pipe",
    ];
    DEAD_SIGNS.iter().any(|sign| message.contains(sign))
}

/// Computes [`ViewportInfo`] from a `DOMSnapshot.captureSnapshot` response.
/// Returns `None` if the snapshot has no layout information.
fn compute_viewport_info(
    dom_snapshot: &Value,
    ax_nodes: &[Value],
    scroll_x: f64,
    scroll_y: f64,
    viewport_w: f64,
    viewport_h: f64,
    page_h: f64,
) -> Option<ViewportInfo> {
    let doc = dom_snapshot["documents"].as_array()?.first()?;
    let backend_ids = doc["nodes"]["backendNodeId"].as_array()?;
    let node_indices = doc["layout"]["nodeIndex"].as_array()?;
    let bounds = doc["layout"]["bounds"].as_array()?;
    if node_indices.is_empty() || bounds.is_empty() {
        return None;
    }

    let ax_ids: HashSet<i64> = ax_nodes
        .iter()
        .filter_map(|n| n["backendDOMNodeId"].as_i64())
        .collect();

    let vp_right = scroll_x + viewport_w;
    let vp_bottom = scroll_y + viewport_h;

    let mut visible_nodes = HashSet::new();
    let mut above_nodes = HashSet::new();
    let mut below_nodes = HashSet::new();

    for (idx_val, rect_val) in node_indices.iter().zip(bounds.iter()) {
        let Some(node_idx) = idx_val.as_u64().map(|v| v as usize) else {
            continue;
        };
        let Some(backend_id) = backend_ids.get(node_idx).and_then(Value::as_i64) else {
            continue;
        };
        let Some(rect) = rect_val.as_array() else {
            continue;
        };
        if rect.len() < 4 {
            continue;
        }
        let x = rect[0].as_f64().unwrap_or(0.0);
        let y = rect[1].as_f64().unwrap_or(0.0);
        let w = rect[2].as_f64().unwrap_or(0.0);
        let h = rect[3].as_f64().unwrap_or(0.0);
        if w <= 0.0 || h <= 0.0 {
            continue;
        }

        let intersects = x < vp_right && (x + w) > scroll_x && y < vp_bottom && (y + h) > scroll_y;
        if intersects {
            visible_nodes.insert(backend_id);
        } else if ax_ids.contains(&backend_id) {
            if (y + h) <= scroll_y {
                above_nodes.insert(backend_id);
            } else if y >= vp_bottom {
                below_nodes.insert(backend_id);
            }
        }
    }

    above_nodes.retain(|id| !visible_nodes.contains(id));
    below_nodes.retain(|id| !visible_nodes.contains(id));

    Some(ViewportInfo {
        scroll_y: scroll_y.round() as i64,
        viewport_height: viewport_h.round() as i64,
        page_height: page_h.round() as i64,
        visible_nodes,
        above_count: above_nodes.len(),
        below_count: below_nodes.len(),
    })
}

/// A failure of a command that names an element: most often because the
/// element has gone from the page.
fn gone_or_failed(message: String) -> Trouble {
    let lost = [
        "No node with given id",
        "Could not find node",
        "does not belong to the document",
        "Node is detached from document",
    ];
    if lost.iter().any(|sign| message.contains(sign)) {
        Trouble::Gone
    } else {
        Trouble::Failed(message)
    }
}

/// Whether a DOM node, as `DOM.describeNode` or `DOM.getFlattenedDocument`
/// lists it, is a field whose value is a secret: a password, a card's details,
/// or a one-time code.
fn is_secret_field(node: &Value) -> bool {
    let is_input = node["nodeName"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("input"));
    let is_textarea = node["nodeName"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("textarea"));
    if !is_input && !is_textarea {
        return false;
    }
    // Attributes come as a flat list: name, value, name, value.
    let attributes: Vec<&str> = node["attributes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let attribute = |name: &str| {
        attributes
            .chunks(2)
            .find(|pair| pair[0].eq_ignore_ascii_case(name))
            .and_then(|pair| pair.get(1))
            .map(|value| value.to_ascii_lowercase())
    };
    if is_input && attribute("type").as_deref() == Some("password") {
        return true;
    }
    attribute("autocomplete").is_some_and(|fill| {
        fill.split_whitespace().any(|token| {
            token.starts_with("cc-")
                || matches!(token, "one-time-code" | "current-password" | "new-password")
        })
    })
}

/// A key as DevTools wants it described.
struct Key {
    key: String,
    code: String,
    virtual_key: u32,
    /// What it writes, if anything.
    text: Option<String>,
}

impl Key {
    fn named(name: &str) -> Option<Self> {
        let plain = |key: &str, code: &str, virtual_key: u32, text: Option<&str>| {
            Some(Self {
                key: key.to_string(),
                code: code.to_string(),
                virtual_key,
                text: text.map(str::to_string),
            })
        };
        match name {
            "Enter" | "Return" => plain("Enter", "Enter", 13, Some("\r")),
            "Tab" => plain("Tab", "Tab", 9, None),
            "Escape" | "Esc" => plain("Escape", "Escape", 27, None),
            "Backspace" => plain("Backspace", "Backspace", 8, None),
            "Delete" => plain("Delete", "Delete", 46, None),
            "Space" | " " => plain(" ", "Space", 32, Some(" ")),
            "ArrowLeft" => plain("ArrowLeft", "ArrowLeft", 37, None),
            "ArrowUp" => plain("ArrowUp", "ArrowUp", 38, None),
            "ArrowRight" => plain("ArrowRight", "ArrowRight", 39, None),
            "ArrowDown" => plain("ArrowDown", "ArrowDown", 40, None),
            "PageUp" => plain("PageUp", "PageUp", 33, None),
            "PageDown" => plain("PageDown", "PageDown", 34, None),
            "End" => plain("End", "End", 35, None),
            "Home" => plain("Home", "Home", 36, None),
            "Shift" | "ShiftLeft" => plain("Shift", "ShiftLeft", 16, None),
            "ShiftRight" => plain("Shift", "ShiftRight", 16, None),
            "Control" | "ControlLeft" | "Ctrl" => plain("Control", "ControlLeft", 17, None),
            "ControlRight" => plain("Control", "ControlRight", 17, None),
            "Alt" | "AltLeft" | "Option" => plain("Alt", "AltLeft", 18, None),
            "AltRight" => plain("Alt", "AltRight", 18, None),
            "Meta" | "MetaLeft" | "Command" => plain("Meta", "MetaLeft", 91, None),
            "MetaRight" => plain("Meta", "MetaRight", 92, None),
            _ => {
                let mut characters = name.chars();
                let (Some(character), None) = (characters.next(), characters.next()) else {
                    return None;
                };
                if character.is_control() {
                    return None;
                }
                let upper = character.to_ascii_uppercase();
                let (code, virtual_key) = match upper {
                    'A'..='Z' => (format!("Key{upper}"), upper as u32),
                    '0'..='9' => (format!("Digit{upper}"), upper as u32),
                    _ => (String::new(), 0),
                };
                Some(Self {
                    key: character.to_string(),
                    code,
                    virtual_key,
                    text: Some(character.to_string()),
                })
            }
        }
    }
}

fn is_cancelled(cancel: Option<&Arc<AtomicBool>>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::SeqCst))
}

fn mutation_wait_js(
    setup_js: &str,
    check_body: &str,
    observe_attrs: bool,
    chunk_ms: u64,
) -> String {
    let attrs = if observe_attrs {
        "attributes: true,"
    } else {
        ""
    };
    format!(
        "new Promise((resolve) => {{
            {setup_js}
            const check = () => {{ {check_body} }};
            if (check()) {{ resolve(true); return; }}
            let done = false;
            const finish = (ok) => {{
                if (done) return;
                done = true;
                observer.disconnect();
                clearTimeout(timer);
                clearInterval(poll);
                resolve(ok);
            }};
            const observer = new MutationObserver(() => {{ if (check()) finish(true); }});
            observer.observe(document.documentElement || document, {{
                childList: true,
                subtree: true,
                {attrs}
                characterData: true
            }});
            const poll = setInterval(() => {{ if (check()) finish(true); }}, 50);
            const timer = setTimeout(() => finish(false), {chunk_ms});
        }})"
    )
}

fn selector_state_wait_js(selector_json: &str, state: SelectorState, chunk_ms: u64) -> String {
    let predicate = match state {
        SelectorState::Attached => "Boolean(el)",
        SelectorState::Detached => "!el",
        SelectorState::Visible => "isVisible(el)",
        SelectorState::Hidden => "!isVisible(el)",
    };
    let setup = format!(
        "const sel = {selector_json};
        const isVisible = (el) => {{
            if (!el || !el.isConnected) return false;
            const rect = el.getBoundingClientRect();
            if (!(rect.width > 0 && rect.height > 0)) return false;
            const style = window.getComputedStyle(el);
            if (!style) return false;
            if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') return false;
            const opacity = parseFloat(style.opacity);
            if (!Number.isNaN(opacity) && opacity <= 0) return false;
            return true;
        }};"
    );
    let check = format!(
        "try {{ const el = document.querySelector(sel); return {predicate}; }} catch (_) {{ return false; }}"
    );
    mutation_wait_js(&setup, &check, true, chunk_ms)
}

/// Validates whether a raw CDP `Domain.method` name is well-formed
/// (`Domain.method` with ASCII alphanumeric characters).
/// Whether a raw `cdp` call may leave state in the DevTools session that an
/// unloaded page would lose: a domain switched on (`Fetch.enable`), an
/// override set (`Emulation.*`, `Network.setExtraHTTPHeaders`), something
/// added (`Page.addScriptToEvaluateOnNewDocument`). Errs on keeping a page
/// awake; reads like `getLayoutMetrics` do not count.
pub fn cdp_call_leaves_state(method: &str) -> bool {
    let Some((domain, cmd)) = method.split_once('.') else {
        return false;
    };
    if cmd == "disable" {
        return false;
    }
    matches!(domain, "Fetch" | "Emulation")
        || cmd == "enable"
        || cmd.starts_with("set")
        || cmd.starts_with("add")
}

pub fn is_cdp_method_allowed(method: &str) -> Result<(), String> {
    let Some((domain, cmd)) = method.split_once('.') else {
        return Err(format!(
            "Invalid CDP method `{method}`: expected `Domain.method` format."
        ));
    };
    if domain.is_empty()
        || cmd.is_empty()
        || cmd.contains('.')
        || !domain.bytes().all(|b| b.is_ascii_alphanumeric())
        || !cmd.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(format!(
            "Invalid CDP method `{method}`: expected ASCII alphanumeric `Domain.method`."
        ));
    }

    Ok(())
}

/// Matches a request `url` against a [`MockRule`] `pattern` using `*` wildcard
/// globbing when `pattern` contains `*`, or substring matching otherwise.
pub fn mock_rule_matches(pattern: &str, url: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    if pattern == "*" {
        return true;
    }
    if !pattern.contains('*') {
        return url.contains(pattern);
    }
    let p: Vec<char> = pattern.chars().collect();
    let u: Vec<char> = url.chars().collect();
    let (mut pi, mut ui) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None::<usize>, 0usize);
    while ui < u.len() {
        if pi < p.len() && p[pi] == u[ui] {
            pi += 1;
            ui += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ui;
            pi += 1;
        } else if let Some(s) = star_idx {
            pi = s + 1;
            match_idx += 1;
            ui = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn headers_value_to_har(headers: &Value) -> Vec<Value> {
    let Some(map) = headers.as_object() else {
        return Vec::new();
    };
    let mut pairs: Vec<(&String, &Value)> = map.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    pairs
        .into_iter()
        .map(|(k, v)| {
            let val = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            json!({ "name": k, "value": val })
        })
        .collect()
}

fn format_iso8601_utc(epoch_secs: f64) -> String {
    if !epoch_secs.is_finite() || epoch_secs <= 0.0 {
        return "1970-01-01T00:00:00.000Z".to_string();
    }
    let total_ms = (epoch_secs * 1000.0).round() as i64;
    let secs = total_ms.div_euclid(1000);
    let millis = total_ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;

    let (year, m, d) = super::audit::civil_from_days(days);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Builds a standard HAR 1.2 JSON object from captured `TabState::network_logs`.
pub fn build_har_from_logs(logs: &[Value]) -> Value {
    let entries: Vec<Value> = logs
        .iter()
        .map(|entry| {
            let method = entry["method"].as_str().unwrap_or("GET");
            let url = entry["url"].as_str().unwrap_or_default();
            let status = entry["status"].as_i64().unwrap_or(0);
            let mime = entry["mime"].as_str().unwrap_or_default();
            let timestamp = entry["timestamp"].as_f64().unwrap_or(0.0);
            let req_headers = headers_value_to_har(&entry["request_headers"]);
            let resp_headers = headers_value_to_har(&entry["response_headers"]);
            let post_data = entry["post_data"].as_str();
            let body_size = post_data.map_or(0, str::len) as i64;

            let mut request = json!({
                "method": method,
                "url": url,
                "httpVersion": "HTTP/1.1",
                "headers": req_headers,
                "queryString": [],
                "headersSize": -1,
                "bodySize": body_size,
            });
            if let Some(text) = post_data {
                request["postData"] = json!({
                    "mimeType": "",
                    "text": text,
                });
            }

            let mut har_entry = json!({
                "startedDateTime": format_iso8601_utc(timestamp),
                "time": 0,
                "request": request,
                "response": {
                    "status": status,
                    "statusText": "",
                    "httpVersion": "HTTP/1.1",
                    "headers": resp_headers,
                    "content": {
                        "size": 0,
                        "mimeType": mime,
                    },
                    "redirectURL": "",
                    "headersSize": -1,
                    "bodySize": -1,
                },
                "cache": {},
                "timings": { "send": 0, "wait": 0, "receive": 0 },
            });
            if let Some(rt) = entry["resource_type"].as_str() {
                har_entry["_resourceType"] = json!(rt);
            }
            har_entry
        })
        .collect();

    json!({
        "log": {
            "version": "1.2",
            "creator": {
                "name": "Orbit",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "entries": entries,
        }
    })
}

fn node_attr<'a>(node: &'a Value, attr_name: &str) -> Option<&'a str> {
    let attrs = node["attributes"].as_array()?;
    let mut i = 0;
    while i + 1 < attrs.len() {
        if attrs[i]
            .as_str()
            .is_some_and(|k| k.eq_ignore_ascii_case(attr_name))
        {
            return attrs[i + 1].as_str();
        }
        i += 2;
    }
    None
}

fn node_matches_simple_css(node: &Value, selector: &str) -> bool {
    if node["nodeType"].as_i64() != Some(1) {
        return false;
    }
    let sel = selector.trim();
    if sel.is_empty() {
        return false;
    }
    // Support simple selectors: `tag`, `#id`, `.class`, `tag#id`, `tag.class1.class2`.
    let mut tag_part = sel;
    let mut id_part: Option<&str> = None;
    let mut classes: Vec<&str> = Vec::new();

    if let Some((before_id, after_id)) = tag_part.split_once('#') {
        tag_part = before_id;
        let mut split_cls = after_id.split('.');
        id_part = split_cls.next().filter(|s| !s.is_empty());
        classes.extend(split_cls.filter(|s| !s.is_empty()));
    } else if let Some((before_cls, after_cls)) = tag_part.split_once('.') {
        tag_part = before_cls;
        classes.extend(after_cls.split('.').filter(|s| !s.is_empty()));
    }

    if !tag_part.is_empty() && tag_part != "*" {
        let node_name = node["localName"]
            .as_str()
            .or_else(|| node["nodeName"].as_str())
            .unwrap_or_default();
        if !node_name.eq_ignore_ascii_case(tag_part) {
            return false;
        }
    }
    if let Some(expected_id) = id_part {
        if node_attr(node, "id") != Some(expected_id) {
            return false;
        }
    }
    if !classes.is_empty() {
        let Some(class_attr) = node_attr(node, "class") else {
            return false;
        };
        let node_classes: Vec<&str> = class_attr.split_whitespace().collect();
        for cls in classes {
            if !node_classes.contains(&cls) {
                return false;
            }
        }
    }
    true
}

fn collect_node_text(node: &Value, out: &mut String) {
    if node["nodeType"].as_i64() == Some(3) {
        if let Some(val) = node["nodeValue"].as_str() {
            out.push_str(val);
        }
        return;
    }
    if let Some(children) = node["children"].as_array() {
        for child in children {
            collect_node_text(child, out);
        }
    }
}

fn remaining_before(until: Instant) -> Option<Duration> {
    let rem = until.checked_duration_since(Instant::now())?;
    if rem.is_zero() {
        None
    } else {
        Some(rem)
    }
}

/// Reads the main frame and its readiness into a newly attached session's
/// state (see [`TabState::seed_from_page`]). Failures leave the state to
/// events alone, as before.
fn seed_frame_state(session: &TabSession) {
    let load_seq_before = super::lock_mutex(&session.state.0).load_seq;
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
    let mut st = super::lock_mutex(lock);
    if st.seed_from_page(&tree["frameTree"]["frame"], ready_state, load_seq_before) {
        cvar.notify_all();
    }
}

fn is_arrived(st: &TabState) -> bool {
    !st.loading
        && st
            .main_url
            .as_deref()
            .is_some_and(|u| !u.is_empty() && u != "about:blank")
}

fn selector_state_str(state: SelectorState) -> &'static str {
    match state {
        SelectorState::Attached => "attached",
        SelectorState::Visible => "visible",
        SelectorState::Hidden => "hidden",
        SelectorState::Detached => "detached",
    }
}

fn dom_watch_spec(what: Wait, value: &str) -> Value {
    match what {
        Wait::Text => json!({ "kind": "text", "text": value }),
        Wait::Selector => json!({ "kind": "selector", "selector": value, "state": "attached" }),
        Wait::SelectorState(state) => json!({
            "kind": "selector",
            "selector": value,
            "state": selector_state_str(state),
        }),
        _ => unreachable!(),
    }
}

fn build_dom_watch_spec(c: &WatchCondition) -> Result<Value, String> {
    match c.kind.as_str() {
        "selector" => Ok(json!({
            "kind": "selector",
            "selector": c.value,
            "state": c.state.as_deref().unwrap_or("attached"),
        })),
        "text" => Ok(json!({
            "kind": "text",
            "text": c.value,
        })),
        "url" => Ok(json!({
            "kind": "url",
            "url": c.value,
        })),
        "attribute" => {
            let attr = c
                .attribute
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "attribute watch condition requires attribute".to_string())?;
            let mut spec = json!({
                "kind": "attribute",
                "selector": c.value,
                "attribute": attr,
            });
            if let Some(expected) = &c.expected {
                spec["value"] = json!(expected);
            }
            Ok(spec)
        }
        other => Err(format!("unsupported watch condition kind: {other}")),
    }
}

fn map_dom_watch_hit(dom_entries: &[(usize, &WatchCondition, Value)], matched: Value) -> WatchHit {
    let sub_idx = matched.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    let (orig_idx, orig_cond, _) = dom_entries
        .get(sub_idx)
        .or_else(|| dom_entries.first())
        .expect("dom_entries non-empty");
    WatchHit {
        matched_index: *orig_idx,
        kind: orig_cond.kind.clone(),
        value: orig_cond.value.clone(),
        detail: matched,
    }
}

struct NetworkWatcherGuard<'a>(&'a Arc<(Mutex<TabState>, Condvar)>);

impl Drop for NetworkWatcherGuard<'_> {
    fn drop(&mut self) {
        let mut st = self
            .0
             .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.network_watchers = st.network_watchers.saturating_sub(1);
    }
}

fn wait_network_watch(
    state: &Arc<(Mutex<TabState>, Condvar)>,
    net_entries: &[(usize, &WatchCondition)],
    until: Instant,
    outer_cancel: Option<&Arc<AtomicBool>>,
    race_cancel: Option<&Arc<AtomicBool>>,
) -> Result<Option<WatchHit>, String> {
    {
        let mut st = state
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.network_watchers += 1;
    }
    // Declared before `st` so `st` (MutexGuard) is always dropped before `_guard` locks in Drop.
    let _guard = NetworkWatcherGuard(state);
    let (lock, cvar) = &**state;
    let mut st = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let pre_existing_ids: HashSet<String> = st
        .network_logs
        .iter()
        .filter_map(|e| e.get("request_id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let mut last_seq = st.network_seq;

    loop {
        if is_cancelled(outer_cancel) || is_cancelled(race_cancel) {
            return Err("Cancelled.".into());
        }
        if st.dead {
            return Ok(None);
        }
        if st.network_seq != last_seq {
            last_seq = st.network_seq;
            for entry in st.network_logs.iter() {
                if entry.get("status").is_none_or(Value::is_null) {
                    continue;
                }
                let is_preexisting = entry
                    .get("request_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| pre_existing_ids.contains(id));
                if is_preexisting {
                    continue;
                }
                let Some(url) = entry.get("url").and_then(Value::as_str) else {
                    continue;
                };
                for (orig_idx, cond) in net_entries {
                    if url.contains(&cond.value) {
                        return Ok(Some(WatchHit {
                            matched_index: *orig_idx,
                            kind: cond.kind.clone(),
                            value: cond.value.clone(),
                            detail: json!({
                                "url": url,
                                "status": entry["status"],
                                "method": entry["method"],
                            }),
                        }));
                    }
                }
            }
        }
        let Some(rem) = remaining_before(until) else {
            return Ok(None);
        };
        let (next_st, _) = cvar
            .wait_timeout(st, rem.min(Duration::from_millis(50)))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st = next_st;
    }
}

fn dom_wait_expression(what: Wait, needle: &str, chunk_ms: u64) -> String {
    match what {
        Wait::Text => mutation_wait_js(
            &format!("const needle = {needle};"),
            // The page and its same-origin frames, as `read` gives them.
            "const has = (d, n) => { if (!d || !d.body) return false; \
             if ((d.body.innerText || '').includes(needle)) return true; if (n > 3) return false; \
             for (const tag of ['iframe', 'frame']) for (const f of d.getElementsByTagName(tag)) { \
             let c = null; try { c = f.contentDocument; } catch (e) {} if (has(c, n + 1)) return true; } \
             return false; }; \
             try { return has(document, 0); } catch (e) { return !!(document.body && document.body.innerText.includes(needle)); }",
            false,
            chunk_ms,
        ),
        Wait::Selector => selector_state_wait_js(needle, SelectorState::Attached, chunk_ms),
        Wait::SelectorState(state) => selector_state_wait_js(needle, state, chunk_ms),
        _ => unreachable!(),
    }
}

fn collect_origin_storage_pairs(origins: &[Value], current_origin: &str) -> Vec<Value> {
    origins
        .iter()
        .filter(|entry| entry["origin"].as_str() == Some(current_origin))
        .filter_map(|entry| entry["localStorage"].as_array())
        .flatten()
        .filter_map(|item| {
            let name = item["name"].as_str()?;
            let value = item["value"].as_str()?;
            Some(json!({ "name": name, "value": value }))
        })
        .collect()
}

enum PiercedQuery<'a> {
    Css(&'a str),
    TextExact(&'a str),
    TextSubstr(String),
}

impl<'a> PiercedQuery<'a> {
    fn parse(locator: &'a str) -> Option<Self> {
        let trimmed = locator.trim();
        if let Some(sel) = trimmed.strip_prefix("css:") {
            return Some(Self::Css(sel.trim()));
        }
        let rest = trimmed.strip_prefix("text=")?.trim();
        let is_quoted = rest.len() >= 2
            && ((rest.starts_with('"') && rest.ends_with('"'))
                || (rest.starts_with('\'') && rest.ends_with('\'')));
        if is_quoted {
            Some(Self::TextExact(&rest[1..rest.len() - 1]))
        } else {
            Some(Self::TextSubstr(rest.to_ascii_lowercase()))
        }
    }

    fn matches_element(&self, node: &Value) -> bool {
        match self {
            Self::Css(sel) => node_matches_simple_css(node, sel),
            Self::TextExact(expected) => {
                let mut text = String::new();
                collect_node_text(node, &mut text);
                text.trim() == *expected
            }
            Self::TextSubstr(needle_lower) => {
                if needle_lower.is_empty() {
                    return false;
                }
                let mut text = String::new();
                collect_node_text(node, &mut text);
                text.to_ascii_lowercase().contains(needle_lower)
            }
        }
    }
}

fn push_pierced_children<'a>(node: &'a Value, stack: &mut Vec<&'a Value>) {
    if let Some(content_doc) = node.get("contentDocument").filter(|v| v.is_object()) {
        stack.push(content_doc);
    }
    if let Some(shadows) = node["shadowRoots"].as_array() {
        stack.extend(shadows.iter().rev());
    }
    if let Some(children) = node["children"].as_array() {
        stack.extend(children.iter().rev());
    }
}

fn find_pierced_node(root: &Value, locator: &str) -> Option<i64> {
    let query = PiercedQuery::parse(locator)?;
    let mut stack: Vec<&Value> = vec![root];
    let mut best_text_match: Option<i64> = None;

    while let Some(node) = stack.pop() {
        if node["nodeType"].as_i64() == Some(1) && query.matches_element(node) {
            if let Some(bid) = node["backendNodeId"].as_i64() {
                if matches!(query, PiercedQuery::Css(_)) {
                    return Some(bid);
                }
                best_text_match = Some(bid);
            }
        }
        push_pierced_children(node, &mut stack);
    }

    best_text_match
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(attributes: &[&str]) -> Value {
        json!({ "nodeName": "INPUT", "backendNodeId": 7, "attributes": attributes })
    }

    #[test]
    fn passwords_cards_and_codes_are_secret() {
        assert!(is_secret_field(&input(&["type", "password"])));
        assert!(is_secret_field(&input(&[
            "type",
            "text",
            "autocomplete",
            "cc-number"
        ])));
        assert!(is_secret_field(&input(&[
            "autocomplete",
            "section-pay CC-CSC"
        ])));
        assert!(is_secret_field(&input(&["autocomplete", "one-time-code"])));
        assert!(is_secret_field(&input(&[
            "type",
            "text",
            "autocomplete",
            "new-password"
        ])));
    }

    #[test]
    fn other_fields_are_not() {
        assert!(!is_secret_field(&input(&[
            "type",
            "text",
            "autocomplete",
            "email"
        ])));
        assert!(!is_secret_field(&input(&[])));
        // Named like a card field, but not an input.
        let div = json!({ "nodeName": "DIV", "attributes": ["autocomplete", "cc-number"] });
        assert!(!is_secret_field(&div));
    }

    #[test]
    fn a_part_of_the_tree_keeps_only_what_is_under_it() {
        let nodes = vec![
            json!({ "nodeId": "1", "childIds": ["2", "5"], "backendDOMNodeId": 10 }),
            json!({ "nodeId": "2", "parentId": "1", "childIds": ["3"], "backendDOMNodeId": 20 }),
            json!({ "nodeId": "3", "parentId": "2", "childIds": [], "backendDOMNodeId": 30 }),
            json!({ "nodeId": "5", "parentId": "1", "childIds": [], "backendDOMNodeId": 50 }),
        ];
        let part = snapshot::filter_subtree(&nodes, 20);
        let ids: Vec<_> = part
            .iter()
            .map(|node| node["nodeId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["2", "3"]);
        assert!(part[0].get("parentId").is_none());
        assert!(snapshot::filter_subtree(&nodes, 99).is_empty());
    }

    #[test]
    fn keys_have_names_and_characters() {
        let enter = Key::named("Enter").unwrap();
        assert_eq!((enter.virtual_key, enter.text.as_deref()), (13, Some("\r")));
        let a = Key::named("a").unwrap();
        assert_eq!(
            (a.code.as_str(), a.virtual_key, a.text.as_deref()),
            ("KeyA", 65, Some("a"))
        );
        assert!(Key::named("ArrowDown").unwrap().text.is_none());
        assert!(Key::named("NoSuchKey").is_none());
        assert!(Key::named("").is_none());
    }

    #[test]
    fn an_element_that_has_gone_is_told_apart() {
        assert_eq!(
            gone_or_failed("No node with given id found".into()),
            Trouble::Gone
        );
        assert_eq!(
            gone_or_failed("Node is detached from document".into()),
            Trouble::Gone
        );
        assert_eq!(
            gone_or_failed("something else".into()),
            Trouble::Failed("something else".into())
        );
    }

    #[test]
    fn tab_state_sees_requested_main_frame_navigations() {
        let mut st = TabState::new();
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };
        // Unknown main frame: nothing counts as the page moving.
        assert!(!st.apply_event(&ev(
            "Page.frameRequestedNavigation",
            json!({ "frameId": "main", "url": "https://a.test/x", "disposition": "currentTab" })
        )));
        assert_eq!(st.nav_seq, 0);

        st.apply_event(&ev(
            "Page.frameNavigated",
            json!({ "frame": { "id": "main", "loaderId": "L1", "url": "https://a.test/form" } }),
        ));
        assert_eq!(st.main_url.as_deref(), Some("https://a.test/form"));
        let before = st.nav_seq;

        // Subframes and new-tab dispositions are not this page navigating.
        assert!(!st.apply_event(&ev(
            "Page.frameRequestedNavigation",
            json!({ "frameId": "sub", "url": "https://b.test/", "disposition": "currentTab" })
        )));
        assert!(!st.apply_event(&ev(
            "Page.frameRequestedNavigation",
            json!({ "frameId": "main", "url": "https://b.test/", "disposition": "newTab" })
        )));
        assert_eq!(st.nav_seq, before);
        assert!(st.pending_nav.is_none());

        // A form POST shows up as a main-frame document request with a new loader.
        st.apply_event(&ev(
            "Network.requestWillBeSent",
            json!({
                "requestId": "L2", "loaderId": "L2", "frameId": "main", "type": "Document",
                "request": { "url": "https://a.test/post", "method": "POST" }
            }),
        ));
        assert!(st.nav_seq > before);
        assert_eq!(st.pending_nav.as_deref(), Some("https://a.test/post"));

        st.apply_event(&ev(
            "Page.frameNavigated",
            json!({ "frame": { "id": "main", "loaderId": "L2", "url": "https://a.test/post" } }),
        ));
        assert!(st.pending_nav.is_none());
        assert_eq!(st.loader_id.as_deref(), Some("L2"));

        // A script navigation that never commits ends when the main frame stops.
        assert!(st.apply_event(&ev(
            "Page.frameRequestedNavigation",
            json!({ "frameId": "main", "url": "https://a.test/dl", "reason": "scriptInitiated" })
        )));
        assert!(st.pending_nav.is_some());
        st.apply_event(&ev(
            "Page.frameStoppedLoading",
            json!({ "frameId": "main" }),
        ));
        assert!(st.pending_nav.is_none());
    }

    #[test]
    fn same_document_seq_counts_only_main_frame_within_document_navs() {
        let mut st = TabState::new();
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };
        st.apply_event(&ev(
            "Page.frameNavigated",
            json!({ "frame": { "id": "main", "loaderId": "L1", "url": "https://a.test/" } }),
        ));
        assert_eq!(st.same_document_seq, 0);

        // A subframe changing its hash does not move the counter.
        st.apply_event(&ev(
            "Page.navigatedWithinDocument",
            json!({ "frameId": "sub", "url": "https://b.test/#x" }),
        ));
        assert_eq!(st.same_document_seq, 0);

        // The main frame going back within its document does, and keeps the loader.
        assert!(st.apply_event(&ev(
            "Page.navigatedWithinDocument",
            json!({ "frameId": "main", "url": "https://a.test/#y" }),
        )));
        assert_eq!(st.same_document_seq, 1);
        assert_eq!(st.loader_id.as_deref(), Some("L1"));
        assert_eq!(st.main_url.as_deref(), Some("https://a.test/#y"));

        // A cross-document navigation moves nav_seq but not the counter.
        let nav_before = st.nav_seq;
        st.apply_event(&ev(
            "Page.frameNavigated",
            json!({ "frame": { "id": "main", "loaderId": "L2", "url": "https://a.test/next" } }),
        ));
        assert!(st.nav_seq > nav_before);
        assert_eq!(st.same_document_seq, 1);
    }

    #[test]
    fn an_iframe_stopping_does_not_end_the_page_load() {
        let mut st = TabState::new();
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };
        st.main_frame_id = Some("main".into());
        st.apply_event(&ev(
            "Page.frameStartedLoading",
            json!({ "frameId": "main" }),
        ));
        assert!(st.loading);
        st.apply_event(&ev("Page.frameStoppedLoading", json!({ "frameId": "ad" })));
        assert!(st.loading, "an iframe stopping is not the page stopping");
        st.apply_event(&ev(
            "Page.frameStoppedLoading",
            json!({ "frameId": "main" }),
        ));
        assert!(!st.loading);
    }

    #[test]
    fn network_idle_skips_unread_answers_and_long_lived_requests() {
        let mut st = TabState::new();
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };
        let ago = |ms: u64| Instant::now() - Duration::from_millis(ms);
        let start = Instant::now();

        // A fetch answered whose body the page never reads: no loadingFinished.
        st.apply_event(&ev(
            "Network.requestWillBeSent",
            json!({ "requestId": "r1", "request": { "url": "https://a.test/consent", "method": "POST" } }),
        ));
        st.apply_event(&ev(
            "Network.responseReceived",
            json!({ "requestId": "r1", "response": { "url": "https://a.test/consent", "status": 200 } }),
        ));
        assert!(st.network_idle_from(start).is_none(), "just answered");
        st.inflight.get_mut("r1").unwrap().answered = Some(ago(600));
        assert!(
            st.network_idle_from(start).is_some(),
            "answered a while ago"
        );

        // A long poll from before the wait, never answered.
        st.inflight.insert(
            "poll".into(),
            Inflight {
                since: ago(5_000),
                answered: None,
            },
        );
        assert!(st.network_idle_from(start).is_some());
        // The same request started just now still holds the wait.
        st.inflight.get_mut("poll").unwrap().since = Instant::now();
        assert!(st.network_idle_from(start).is_none());
        st.apply_event(&ev(
            "Network.loadingFinished",
            json!({ "requestId": "poll" }),
        ));
        let from = st.network_idle_from(start).unwrap();
        assert!(
            from.elapsed() < Duration::from_millis(100),
            "quiet counts from the last finish"
        );
    }

    #[test]
    fn tab_state_tracks_events_and_caps_logs() {
        let mut st = TabState::new();
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };

        assert!(st.apply_event(&ev("Page.frameStartedLoading", json!({}))));
        assert!(st.loading);

        // Subframe navigation should not bump nav_seq.
        assert!(!st.apply_event(&ev(
            "Page.frameNavigated",
            json!({ "frame": { "id": "sub", "parentId": "main", "loaderId": "sub-1" } })
        )));
        assert_eq!(st.nav_seq, 0);

        // Main frame navigation bumps nav_seq and loader_id.
        assert!(st.apply_event(&ev(
            "Page.frameNavigated",
            json!({ "frame": { "id": "main", "loaderId": "L1" } })
        )));
        assert_eq!(st.nav_seq, 1);
        assert_eq!(st.loader_id.as_deref(), Some("L1"));

        assert!(st.apply_event(&ev("Page.navigatedWithinDocument", json!({}))));
        assert_eq!(st.nav_seq, 2);
        // No main frame id on the event: not counted as same-document.
        assert_eq!(st.same_document_seq, 0);

        assert!(st.apply_event(&ev("Page.loadEventFired", json!({}))));
        assert!(!st.loading);
        assert_eq!(st.load_seq, 1);

        // Favicon is ignored for inflight tracking.
        st.apply_event(&ev(
            "Network.requestWillBeSent",
            json!({ "requestId": "r0", "request": { "url": "https://a.test/favicon.ico", "method": "GET" } }),
        ));
        assert!(st.inflight.is_empty());

        st.apply_event(&ev(
            "Network.requestWillBeSent",
            json!({ "requestId": "r1", "request": { "url": "https://a.test/api", "method": "POST" } }),
        ));
        assert!(st.inflight.contains_key("r1"));

        st.apply_event(&ev(
            "Network.responseReceived",
            json!({ "requestId": "r1", "response": { "url": "https://a.test/api", "status": 201, "mimeType": "application/json" } }),
        ));
        assert_eq!(st.network_logs.len(), 1);
        assert_eq!(st.network_logs[0]["method"], "POST");
        assert_eq!(st.network_logs[0]["status"], 201);

        st.apply_event(&ev("Network.loadingFinished", json!({ "requestId": "r1" })));
        assert!(st.inflight.is_empty());

        // Dialog lifecycle & file chooser counter.
        st.apply_event(&ev(
            "Page.javascriptDialogOpening",
            json!({ "type": "confirm", "message": "Sure?", "defaultPrompt": "" }),
        ));
        assert_eq!(
            st.pending_dialog.as_ref().unwrap()["message"],
            json!("Sure?")
        );
        st.apply_event(&ev("Page.javascriptDialogClosed", json!({})));
        assert!(st.pending_dialog.is_none());

        st.apply_event(&ev("Page.fileChooserOpened", json!({})));
        assert_eq!(st.file_chooser_count, 1);

        // Console cap at MAX_LOGS.
        for i in 0..(MAX_LOGS + 10) {
            st.apply_event(&ev(
                "Runtime.consoleAPICalled",
                json!({ "type": "log", "args": [{ "value": format!("msg-{i}") }], "timestamp": i as f64 }),
            ));
        }
        assert_eq!(st.console_logs.len(), MAX_LOGS);
        assert_eq!(st.console_logs.front().unwrap()["text"], "msg-10");
    }

    #[test]
    fn viewport_info_partitions_visible_above_and_below() {
        let snap = json!({
            "documents": [{
                "nodes": { "backendNodeId": [10, 20, 30, 40] },
                "layout": {
                    "nodeIndex": [0, 1, 2, 3],
                    "bounds": [
                        [0.0, 50.0, 100.0, 40.0],    // above (y+h = 90 <= 200)
                        [0.0, 250.0, 100.0, 40.0],   // visible (intersects [200, 800])
                        [0.0, 850.0, 100.0, 40.0],   // below (y = 850 >= 800)
                        [0.0, 300.0, 0.0, 0.0]       // zero-sized (ignored)
                    ]
                }
            }]
        });
        let ax_nodes = vec![
            json!({ "backendDOMNodeId": 10 }),
            json!({ "backendDOMNodeId": 20 }),
            json!({ "backendDOMNodeId": 30 }),
            json!({ "backendDOMNodeId": 40 }),
        ];
        let vp = compute_viewport_info(&snap, &ax_nodes, 0.0, 200.0, 1000.0, 600.0, 2000.0)
            .expect("viewport info");
        assert!(vp.visible_nodes.contains(&20));
        assert!(!vp.visible_nodes.contains(&10));
        assert!(!vp.visible_nodes.contains(&30));
        assert!(!vp.visible_nodes.contains(&40));
        assert_eq!(vp.above_count, 1);
        assert_eq!(vp.below_count, 1);
        assert_eq!(vp.scroll_y, 200);
        assert_eq!(vp.viewport_height, 600);
        assert_eq!(vp.page_height, 2000);

        // Empty layout falls back to None.
        let empty = json!({ "documents": [{ "nodes": { "backendNodeId": [] }, "layout": { "nodeIndex": [], "bounds": [] } }] });
        assert!(compute_viewport_info(&empty, &ax_nodes, 0.0, 0.0, 1000.0, 600.0, 600.0).is_none());
    }

    #[test]
    fn dead_session_errors_are_recognized() {
        assert!(is_session_dead_error("the page went away"));
        assert!(is_session_dead_error("Session with given id not found"));
        assert!(is_session_dead_error("Target closed"));
        assert!(!is_session_dead_error("No node with given id"));
    }

    #[test]
    fn tab_state_tracks_oopif_child_frames() {
        let mut st = TabState::new();
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };

        // Non-iframe targets (e.g. worker) are ignored.
        assert!(!st.apply_event(&ev(
            "Target.attachedToTarget",
            json!({
                "sessionId": "S-worker",
                "targetInfo": { "type": "worker", "url": "https://a.test/w.js", "title": "" }
            }),
        )));
        assert!(st.child_frames.is_empty());

        // Iframe target is tracked by sessionId.
        assert!(st.apply_event(&ev(
            "Target.attachedToTarget",
            json!({
                "sessionId": "S-iframe-1",
                "targetInfo": {
                    "targetId": "T-iframe-1",
                    "type": "iframe",
                    "url": "https://embed.example/form",
                    "title": "Payment"
                }
            }),
        )));
        assert_eq!(st.child_frames.len(), 1);
        assert_eq!(
            st.child_frames.get("S-iframe-1"),
            Some(&ChildFrame {
                target_id: "T-iframe-1".to_string(),
                url: "https://embed.example/form".to_string(),
                title: "Payment".to_string(),
            })
        );
        assert_eq!(
            st.resolve_oopif_session("main", "https://embed.example/form"),
            None
        );
        assert_eq!(
            st.resolve_oopif_session("T-iframe-1", ""),
            Some("S-iframe-1".to_string())
        );
        assert_eq!(
            st.resolve_oopif_session("cef-frame-42", "https://embed.example/form"),
            Some("S-iframe-1".to_string())
        );
        assert_eq!(
            st.resolve_oopif_session("cef-frame-42", "https://embed.example/form/#section"),
            Some("S-iframe-1".to_string())
        );
        assert_eq!(
            st.resolve_oopif_session("cef-frame-99", "https://other.example/"),
            None
        );

        // Detaching removes the child frame.
        assert!(st.apply_event(&ev(
            "Target.detachedFromTarget",
            json!({ "sessionId": "S-iframe-1" }),
        )));
        assert!(st.child_frames.is_empty());
    }

    #[test]
    fn detach_and_evict_missing_target_does_not_panic() {
        Page::detach_and_evict("nonexistent-target-id-for-unit-test");
    }

    #[test]
    fn user_eval_params_ask_v8_to_terminate_at_the_timeout() {
        let params = user_eval_params("while(true){}", Duration::from_millis(1500));
        assert_eq!(params["expression"], "while(true){}");
        assert_eq!(params["timeout"].as_u64(), Some(1500));
        assert_eq!(params["awaitPromise"], true);
        assert_eq!(params["returnByValue"], true);
        let tiny = user_eval_params("1", Duration::from_micros(10));
        assert_eq!(tiny["timeout"].as_u64(), Some(1));
    }

    #[test]
    fn eval_errors_are_classified_as_terminated_or_timed_out() {
        assert!(is_terminated_error("Execution was terminated"));
        assert!(!is_terminated_error("Runtime.evaluate timed out"));
        assert!(is_timeout_error("Runtime.evaluate timed out"));
        assert!(!is_timeout_error("Execution was terminated"));
        assert!(!is_timeout_error("Target closed"));
    }

    #[test]
    fn eval_overrun_message_names_timeout_and_whether_script_was_stopped() {
        let stopped = eval_overrun_message(Duration::from_millis(1500), true);
        assert!(stopped.contains("stopped because it ran past timeout_ms (1500 ms)"));
        let pending = eval_overrun_message(Duration::from_millis(1500), false);
        assert!(pending.contains("timeout_ms (1500 ms)"));
        assert!(!pending.contains("stopped"));
    }

    #[test]
    fn build_rect_clip_translates_frame_offset_and_scroll_and_clamps_size() {
        let clip = build_rect_clip(10.0, 20.0, 120.5, 45.0, (30.0, 40.0), 5.0, 200.0);
        assert_eq!(clip["x"].as_f64(), Some(45.0));
        assert_eq!(clip["y"].as_f64(), Some(260.0));
        assert_eq!(clip["width"].as_f64(), Some(120.5));
        assert_eq!(clip["height"].as_f64(), Some(45.0));
        assert_eq!(clip["scale"].as_i64(), Some(1));

        let tiny = build_rect_clip(0.0, 0.0, 0.25, 0.0, (0.0, 0.0), 0.0, 0.0);
        assert_eq!(tiny["width"].as_f64(), Some(1.0));
        assert_eq!(tiny["height"].as_f64(), Some(1.0));
    }

    #[test]
    fn parse_renderer_rect_reads_valid_rect_and_rejects_missing() {
        let ok = json!({
            "ok": true,
            "x": 50.0,
            "y": 60.0,
            "rect": { "left": 10.0, "top": 20.0, "width": 80.0, "height": 80.0 }
        });
        assert_eq!(
            parse_renderer_rect(&ok).ok(),
            Some((10.0, 20.0, 80.0, 80.0))
        );

        let missing = json!({ "ok": true, "x": 50.0, "y": 60.0 });
        assert!(parse_renderer_rect(&missing).is_err());
    }

    #[test]
    fn parse_key_combo_expands_modifiers_and_preserves_plus_and_meta() {
        assert_eq!(
            parse_key_combo("Shift+ArrowDown", &[]),
            ("ArrowDown".into(), vec!["shift".into()])
        );
        assert_eq!(
            parse_key_combo("Control+a", &[]),
            ("a".into(), vec!["control".into()])
        );
        assert_eq!(
            parse_key_combo("ControlOrMeta+a", &[]),
            ("a".into(), vec!["meta".into()])
        );
        assert_eq!(
            parse_key_combo("CtrlOrMeta+Shift+z", &["alt".into()]),
            (
                "z".into(),
                vec!["meta".into(), "shift".into(), "alt".into()]
            )
        );
        assert_eq!(
            parse_key_combo("Option+ArrowLeft", &[]),
            ("ArrowLeft".into(), vec!["alt".into()])
        );
        assert_eq!(
            parse_key_combo("Meta+w", &[]),
            ("w".into(), vec!["meta".into()])
        );
        assert_eq!(
            parse_key_combo("Command+t", &[]),
            ("t".into(), vec!["meta".into()])
        );
        // Bare "+" stays "+" and "Shift++" keeps "+" as the key.
        assert_eq!(parse_key_combo("+", &[]), ("+".into(), vec![]));
        assert_eq!(
            parse_key_combo("Shift++", &[]),
            ("+".into(), vec!["shift".into()])
        );
        // Deduplicates overlapping extra modifiers.
        assert_eq!(
            parse_key_combo("Ctrl+a", &["control".into(), "shift".into()]),
            ("a".into(), vec!["control".into(), "shift".into()])
        );
    }

    #[test]
    fn mac_editing_commands_cover_shortcuts_without_text_inserts() {
        let held = |mods: &[&str]| {
            modifiers_bitmask(&mods.iter().map(|m| m.to_string()).collect::<Vec<_>>())
        };
        let commands = |combo: &str| {
            let (key, mods) = parse_key_combo(combo, &[]);
            mac_editing_commands(&Key::named(&key).unwrap().code, modifiers_bitmask(&mods))
        };
        assert_eq!(commands("Meta+a"), vec!["selectAll"]);
        assert_eq!(commands("ControlOrMeta+a"), vec!["selectAll"]);
        assert_eq!(commands("Meta+z"), vec!["undo"]);
        assert_eq!(commands("Meta+Shift+z"), vec!["redo"]);
        assert_eq!(commands("Meta+x"), vec!["cut"]);
        assert_eq!(commands("Meta+c"), vec!["copy"]);
        assert_eq!(commands("Meta+v"), vec!["paste"]);
        assert_eq!(commands("Meta+ArrowLeft"), vec!["moveToLeftEndOfLine"]);
        assert_eq!(
            commands("Shift+Meta+ArrowRight"),
            vec!["moveToRightEndOfLineAndModifySelection"]
        );
        assert_eq!(commands("Alt+ArrowLeft"), vec!["moveWordLeft"]);
        assert_eq!(commands("Control+a"), vec!["moveToBeginningOfParagraph"]);
        assert_eq!(commands("Control+e"), vec!["moveToEndOfParagraph"]);
        assert_eq!(commands("Backspace"), vec!["deleteBackward"]);
        // insert* commands are dropped; the rest of a list survives.
        assert!(commands("Enter").is_empty());
        assert_eq!(commands("Control+o"), vec!["moveBackward"]);
        // Unbound combos and plain letters send no commands.
        assert!(commands("a").is_empty());
        assert!(commands("Meta+w").is_empty());
        assert!(mac_editing_commands("KeyA", held(&["alt", "meta"])).is_empty());
    }

    #[test]
    fn describe_key_combo_names_modifiers_and_key() {
        let mods = |m: &[&str]| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(describe_key_combo("a", &mods(&["meta"])), "Meta+A");
        assert_eq!(
            describe_key_combo("z", &mods(&["meta", "shift"])),
            "Meta+Shift+Z"
        );
        assert_eq!(
            describe_key_combo("ArrowDown", &mods(&["shift"])),
            "Shift+ArrowDown"
        );
        assert_eq!(describe_key_combo("a", &mods(&["control"])), "Control+A");
        assert_eq!(describe_key_combo("Enter", &[]), "Enter");
        assert_eq!(describe_key_combo("a", &[]), "a");
        assert_eq!(describe_key_combo("+", &mods(&["shift"])), "Shift++");
    }

    #[test]
    fn a_session_holds_live_state_while_rules_or_a_chooser_are_in_force() {
        let mut st = TabState::new();
        assert!(!st.has_live_state());
        st.mock_rules.push(MockRule {
            url_pattern: "*".into(),
            status: 200,
            headers: Vec::new(),
            body: String::new(),
        });
        assert!(st.has_live_state());
        st.mock_rules.clear();
        st.blocks_urls = true;
        assert!(st.has_live_state());
        st.blocks_urls = false;
        st.apply_event(&Event {
            method: "Page.fileChooserOpened".into(),
            params: json!({ "mode": "selectSingle" }),
        });
        assert!(st.has_live_state());
        st.last_file_chooser = None;
        st.raw_state = true;
        assert!(st.has_live_state());
    }

    #[test]
    fn raw_cdp_calls_that_set_or_enable_leave_state_and_reads_do_not() {
        for leaves in [
            "Fetch.enable",
            "Fetch.continueRequest",
            "Emulation.setDeviceMetricsOverride",
            "Network.setExtraHTTPHeaders",
            "Page.addScriptToEvaluateOnNewDocument",
            "Debugger.enable",
        ] {
            assert!(cdp_call_leaves_state(leaves), "{leaves}");
        }
        for not in [
            "Page.getLayoutMetrics",
            "Runtime.evaluate",
            "Fetch.disable",
            "Network.getCookies",
            "nonsense",
        ] {
            assert!(!cdp_call_leaves_state(not), "{not}");
        }
    }

    #[test]
    fn a_page_with_no_session_holds_no_live_state() {
        assert!(!Page::has_live_state("no-such-target"));
    }

    #[test]
    fn file_chooser_captured_and_cleared_on_main_frame_navigation() {
        let mut st = TabState::new();
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };

        assert!(st.last_file_chooser.is_none());
        assert!(st.apply_event(&ev(
            "Page.fileChooserOpened",
            json!({ "backendNodeId": 42, "mode": "selectMultiple" }),
        )));
        assert_eq!(st.file_chooser_count, 1);
        assert_eq!(
            st.last_file_chooser,
            Some(PendingFileChooser {
                backend_node_id: Some(42),
                mode: "selectMultiple".into(),
            })
        );

        // Subframe navigation does NOT clear last_file_chooser.
        assert!(!st.apply_event(&ev(
            "Page.frameNavigated",
            json!({ "frame": { "id": "sub", "parentId": "main", "loaderId": "sub-1" } }),
        )));
        assert!(st.last_file_chooser.is_some());

        // Main-frame navigation DOES clear last_file_chooser.
        assert!(st.apply_event(&ev(
            "Page.frameNavigated",
            json!({ "frame": { "id": "main", "loaderId": "L2" } }),
        )));
        assert!(st.last_file_chooser.is_none());
    }

    #[test]
    fn drag_interpolation_clamps_steps_and_ends_at_target() {
        let pts = interpolate_drag_points((0.0, 0.0), (100.0, 200.0), 4);
        assert_eq!(pts.len(), 4);
        assert_eq!(pts[0], (25.0, 50.0));
        assert_eq!(pts[1], (50.0, 100.0));
        assert_eq!(pts[2], (75.0, 150.0));
        assert_eq!(pts[3], (100.0, 200.0));

        // Clamps 0 -> 1 and 100 -> 50.
        let one = interpolate_drag_points((10.0, 20.0), (30.0, 40.0), 0);
        assert_eq!(one, vec![(30.0, 40.0)]);
        let fifty = interpolate_drag_points((0.0, 0.0), (50.0, 100.0), 100);
        assert_eq!(fifty.len(), 50);
        assert_eq!(*fifty.last().unwrap(), (50.0, 100.0));
    }

    #[test]
    fn cdp_method_validation_allows_all_well_formed_methods() {
        for ok in [
            "Emulation.setGeolocationOverride",
            "DOM.getDocument",
            "CSS.getMatchedStylesForNode",
            "Page.printToPDF",
            "Network.getCookies",
            "Storage.clearCookies",
            "Performance.getMetrics",
            "Accessibility.getFullAXTree",
            "Overlay.highlightNode",
            "Input.dispatchKeyEvent",
            "Runtime.evaluate",
            "Fetch.enable",
            "Security.enable",
            "Log.enable",
            "Audits.enable",
            "Animation.setPlaybackRate",
            "Media.enable",
            "WebAudio.enable",
            "Target.getTargetInfo",
            "Browser.close",
            "Browser.getVersion",
            "SystemInfo.getInfo",
            "Extensions.loadUnpacked",
            "Memory.simulatePressureNotification",
            "HeadlessExperimental.beginFrame",
            "Tethering.bind",
            "Target.createBrowserContext",
            "Target.disposeBrowserContext",
            "Target.createTarget",
            "Target.closeTarget",
            "Target.exposeDevToolsProtocol",
            "Target.setAutoAttach",
        ] {
            assert!(
                is_cdp_method_allowed(ok).is_ok(),
                "expected `{ok}` to be allowed"
            );
        }

        // Malformed method strings are rejected.
        for bad in [
            "",
            "Page",
            ".enable",
            "Page.",
            "Page.enable.extra",
            "Page.enable ",
            "Page/enable",
            "Page.enable_now",
        ] {
            assert!(
                is_cdp_method_allowed(bad).is_err(),
                "expected malformed `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn mock_rule_matches_supports_substring_and_glob() {
        assert!(!mock_rule_matches("", "https://example.com/api"));
        assert!(mock_rule_matches("*", "https://example.com/api"));
        assert!(mock_rule_matches(
            "/api/v1",
            "https://example.com/api/v1/users"
        ));
        assert!(!mock_rule_matches(
            "/api/v2",
            "https://example.com/api/v1/users"
        ));
        assert!(mock_rule_matches(
            "https://example.com/api/*",
            "https://example.com/api/v1/users"
        ));
        assert!(mock_rule_matches("*.png", "https://cdn.test/img/logo.png"));
        assert!(!mock_rule_matches("*.png", "https://cdn.test/img/logo.jpg"));
        assert!(mock_rule_matches(
            "*/users/*/profile",
            "https://api.test/v1/users/42/profile"
        ));
        assert!(!mock_rule_matches(
            "*/users/*/profile",
            "https://api.test/v1/users/42/settings"
        ));
    }

    #[test]
    fn export_har_builds_valid_har_1_2_from_captured_network_logs() {
        let mut st = TabState::new();
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };

        st.apply_event(&ev(
            "Network.requestWillBeSent",
            json!({
                "requestId": "req-1",
                "type": "Fetch",
                "wallTime": 1700000000.5,
                "request": {
                    "url": "https://api.example.test/items",
                    "method": "POST",
                    "headers": { "Content-Type": "application/json", "X-Token": "abc" },
                    "postData": "{\"name\":\"orbit\"}"
                }
            }),
        ));
        st.apply_event(&ev(
            "Network.responseReceived",
            json!({
                "requestId": "req-1",
                "type": "Fetch",
                "response": {
                    "url": "https://api.example.test/items",
                    "status": 201,
                    "mimeType": "application/json",
                    "headers": { "X-Created": "1" }
                }
            }),
        ));

        let logs: Vec<Value> = st.network_logs.iter().cloned().collect();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0]["resource_type"], "Fetch");
        assert_eq!(logs[0]["post_data"], "{\"name\":\"orbit\"}");
        assert_eq!(logs[0]["request_headers"]["X-Token"], "abc");
        assert_eq!(logs[0]["response_headers"]["X-Created"], "1");

        let har = build_har_from_logs(&logs);
        assert_eq!(har["log"]["version"], "1.2");
        assert_eq!(har["log"]["creator"]["name"], "Orbit");
        let entries = har["log"]["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e["startedDateTime"], "2023-11-14T22:13:20.500Z");
        assert_eq!(e["request"]["method"], "POST");
        assert_eq!(e["request"]["url"], "https://api.example.test/items");
        assert_eq!(e["request"]["postData"]["text"], "{\"name\":\"orbit\"}");
        assert_eq!(e["request"]["bodySize"], 16);
        assert_eq!(e["response"]["status"], 201);
        assert_eq!(e["response"]["content"]["mimeType"], "application/json");
        assert_eq!(e["_resourceType"], "Fetch");
    }

    #[test]
    fn selector_state_wait_js_handles_all_four_states() {
        let sel = Value::from("#submit").to_string();
        for (state, expected_pred) in [
            (SelectorState::Attached, "Boolean(el)"),
            (SelectorState::Detached, "!el"),
            (SelectorState::Visible, "isVisible(el)"),
            (SelectorState::Hidden, "!isVisible(el)"),
        ] {
            let js = selector_state_wait_js(&sel, state, 50);
            assert!(js.contains("MutationObserver"));
            assert!(js.contains("setInterval"));
            assert!(js.contains("getBoundingClientRect"));
            assert!(js.contains("getComputedStyle"));
            assert!(
                js.contains(expected_pred),
                "state {state:?} missing predicate `{expected_pred}`"
            );
        }

        let flag = Arc::new(AtomicBool::new(false));
        assert!(!is_cancelled(None));
        assert!(!is_cancelled(Some(&flag)));
        flag.store(true, Ordering::SeqCst);
        assert!(is_cancelled(Some(&flag)));
    }

    #[test]
    fn find_pierced_node_walks_closed_shadow_roots() {
        let doc_root = json!({
            "nodeType": 9,
            "children": [{
                "nodeType": 1,
                "localName": "div",
                "backendNodeId": 10,
                "attributes": ["id", "host"],
                "shadowRoots": [{
                    "nodeType": 11,
                    "shadowRootType": "closed",
                    "children": [{
                        "nodeType": 1,
                        "localName": "button",
                        "backendNodeId": 42,
                        "attributes": ["id", "secret-btn", "class", "primary action"],
                        "children": [{
                            "nodeType": 3,
                            "nodeValue": "Secret Submit"
                        }]
                    }]
                }]
            }]
        });

        assert_eq!(find_pierced_node(&doc_root, "css:#secret-btn"), Some(42));
        assert_eq!(find_pierced_node(&doc_root, "css:button.primary"), Some(42));
        assert_eq!(
            find_pierced_node(&doc_root, "text=\"Secret Submit\""),
            Some(42)
        );
        assert_eq!(find_pierced_node(&doc_root, "text=secret"), Some(42));
        assert_eq!(find_pierced_node(&doc_root, "css:#missing"), None);
    }

    #[test]
    fn stop_runaway_script_returns_false_on_dead_session_and_failed_terminate() {
        let mut terminate_called = false;
        assert!(!decide_stop_runaway_script(
            true,
            || panic!("probe should not run with a pending dialog"),
            || {
                terminate_called = true;
                Ok(json!({}))
            },
        ));
        assert!(!terminate_called);

        assert!(!decide_stop_runaway_script(
            false,
            || Ok(json!(0)),
            || panic!("terminate should not run when isolate is idle"),
        ));

        for dead_or_transport in [
            "Target closed",
            "the page went away",
            "Session with given id not found",
            "Broken pipe",
        ] {
            assert!(!decide_stop_runaway_script(
                false,
                || Err(dead_or_transport.to_string()),
                || panic!("terminate should not run on {dead_or_transport}"),
            ));
        }

        assert!(!decide_stop_runaway_script(
            false,
            || Err("Runtime.evaluate timed out".to_string()),
            || Err("Target closed".to_string()),
        ));

        assert!(decide_stop_runaway_script(
            false,
            || Err("Runtime.evaluate timed out".to_string()),
            || Ok(json!({})),
        ));
    }

    fn main_frame(url: &str) -> Value {
        json!({ "id": "main", "loaderId": "L1", "url": url })
    }

    #[test]
    fn seeding_recovers_a_navigation_committed_before_attach() {
        // What the 15 s `open` stalls logged: load events seen, the main-frame
        // `Page.frameNavigated` not (it fired before `Page.enable`).
        let ev = |method: &str| Event {
            method: method.to_string(),
            params: json!({}),
        };
        let mut st = TabState::new();
        st.apply_event(&ev("Page.loadEventFired"));
        st.apply_event(&ev("Page.frameStoppedLoading"));
        assert!(
            !is_arrived(&st),
            "the bug: a loaded page that never reads as arrived"
        );

        assert!(st.seed_from_page(&main_frame("http://127.0.0.1/basic"), Some("complete"), 0));
        assert!(is_arrived(&st));
        assert_eq!(st.main_frame_id.as_deref(), Some("main"));
        assert_eq!(st.loader_id.as_deref(), Some("L1"));
    }

    #[test]
    fn seeding_mid_load_waits_for_the_load_event() {
        let mut st = TabState::new();
        st.seed_from_page(
            &main_frame("http://127.0.0.1/basic"),
            Some("interactive"),
            0,
        );
        assert!(st.loading);
        assert!(!is_arrived(&st), "known address, not yet loaded");

        st.apply_event(&Event {
            method: "Page.loadEventFired".into(),
            params: json!({}),
        });
        assert!(is_arrived(&st));
    }

    #[test]
    fn seeding_does_not_undo_a_load_event_that_landed_meanwhile() {
        // readyState was read as "loading", but the load event got there first.
        let mut st = TabState::new();
        st.apply_event(&Event {
            method: "Page.loadEventFired".into(),
            params: json!({}),
        });
        st.seed_from_page(&main_frame("http://127.0.0.1/basic"), Some("loading"), 0);
        assert!(!st.loading);
        assert!(is_arrived(&st));
    }

    #[test]
    fn seeding_keeps_what_events_already_set() {
        let mut st = TabState::new();
        st.main_url = Some("http://127.0.0.1/newer".into());
        st.main_frame_id = Some("main".into());
        st.loader_id = Some("L2".into());
        assert!(!st.seed_from_page(&main_frame("http://127.0.0.1/basic"), Some("complete"), 0));
        assert_eq!(st.main_url.as_deref(), Some("http://127.0.0.1/newer"));
        assert_eq!(st.loader_id.as_deref(), Some("L2"));
    }

    #[test]
    fn arrival_and_dom_watch_spec_helpers() {
        let mut st = TabState::new();
        assert!(!is_arrived(&st));

        st.main_url = Some("about:blank".to_string());
        assert!(!is_arrived(&st));

        st.main_url = Some("https://example.test/page".to_string());
        st.loading = true;
        assert!(!is_arrived(&st));

        st.loading = false;
        assert!(is_arrived(&st));

        assert_eq!(
            dom_watch_spec(Wait::Text, "READY_40MS"),
            json!({ "kind": "text", "text": "READY_40MS" })
        );
        assert_eq!(
            dom_watch_spec(Wait::Selector, "#late-el"),
            json!({ "kind": "selector", "selector": "#late-el", "state": "attached" })
        );
        assert_eq!(
            dom_watch_spec(Wait::SelectorState(SelectorState::Visible), "#late-el"),
            json!({ "kind": "selector", "selector": "#late-el", "state": "visible" })
        );
        assert_eq!(
            dom_watch_spec(Wait::SelectorState(SelectorState::Hidden), "#late-el"),
            json!({ "kind": "selector", "selector": "#late-el", "state": "hidden" })
        );
        assert_eq!(
            dom_watch_spec(Wait::SelectorState(SelectorState::Detached), "#late-el"),
            json!({ "kind": "selector", "selector": "#late-el", "state": "detached" })
        );
    }

    #[test]
    fn network_response_populates_api_index_and_wakes_active_watchers() {
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };
        let mut st = TabState::new();
        st.apply_event(&ev(
            "Network.requestWillBeSent",
            json!({
                "requestId": "req-1",
                "type": "Fetch",
                "request": {
                    "url": "https://example.com/api/items?page=1&limit=5",
                    "method": "GET",
                    "headers": { "X-CSRF-Token": "secret-val" }
                }
            }),
        ));
        // No active network watchers -> returns false, but still records api_index & bumps seq.
        assert!(!st.apply_event(&ev(
            "Network.responseReceived",
            json!({
                "requestId": "req-1",
                "type": "Fetch",
                "response": {
                    "url": "https://example.com/api/items?page=1&limit=5",
                    "status": 200,
                    "mimeType": "application/json"
                }
            })
        )));
        assert_eq!(st.network_seq, 1);
        let apis = st.api_index.list(None, 10);
        assert_eq!(apis.len(), 1);
        assert_eq!(apis[0]["template"], "/api/items");
        assert_eq!(apis[0]["auth_headers"], json!(["x-csrf-token"]));

        // Active network watcher -> apply_event returns true to wake Condvar.
        st.network_watchers = 1;
        assert!(st.apply_event(&ev(
            "Network.responseReceived",
            json!({
                "requestId": "req-2",
                "type": "Fetch",
                "response": {
                    "url": "https://example.com/api/items?page=2&limit=5",
                    "status": 200,
                    "mimeType": "application/json"
                }
            })
        )));
        assert_eq!(st.network_seq, 2);
    }

    #[test]
    fn wait_network_watch_matches_new_entries_and_decrements_watcher_count() {
        let ev = |method: &str, params: Value| Event {
            method: method.to_string(),
            params,
        };
        let state = Arc::new((Mutex::new(TabState::new()), Condvar::new()));
        {
            let mut st = state.0.lock().unwrap();
            st.apply_event(&ev(
                "Network.responseReceived",
                json!({
                    "requestId": "old-1",
                    "response": {
                        "url": "https://example.com/api/items?page=2",
                        "status": 200,
                        "mimeType": "application/json"
                    }
                }),
            ));
        }

        let state_bg = state.clone();
        let handle = thread::spawn(move || {
            let mut st = state_bg.0.lock().unwrap();
            while st.network_watchers == 0 {
                drop(st);
                thread::yield_now();
                st = state_bg.0.lock().unwrap();
            }
            let wake = st.apply_event(&ev(
                "Network.responseReceived",
                json!({
                    "requestId": "new-2",
                    "response": {
                        "url": "https://example.com/api/items?page=2",
                        "status": 200,
                        "mimeType": "application/json"
                    }
                }),
            ));
            assert!(wake);
            state_bg.1.notify_all();
        });

        let cond = WatchCondition {
            kind: "network".into(),
            value: "page=2".into(),
            state: None,
            attribute: None,
            expected: None,
        };
        let hit = wait_network_watch(
            &state,
            &[(3, &cond)],
            Instant::now() + Duration::from_secs(2),
            None,
            None,
        )
        .unwrap()
        .expect("should match new network response");

        assert_eq!(hit.matched_index, 3);
        assert_eq!(hit.kind, "network");
        assert_eq!(hit.value, "page=2");
        assert_eq!(hit.detail["status"], 200);
        assert_eq!(state.0.lock().unwrap().network_watchers, 0);
        handle.join().unwrap();
    }

    #[test]
    fn attach_lock_serializes_same_target_and_prunes_dead_entries() {
        let target_a = "unit-test-attach-lock-target-a";
        let target_b = "unit-test-attach-lock-target-b";
        let lock_a1 = attach_lock_for(target_a);
        let lock_a2 = attach_lock_for(target_a);
        let lock_b = attach_lock_for(target_b);

        assert!(Arc::ptr_eq(&lock_a1, &lock_a2));
        assert!(!Arc::ptr_eq(&lock_a1, &lock_b));

        drop(lock_a1);
        drop(lock_a2);
        drop(lock_b);

        // Next lookup triggers `retain`, pruning released targets.
        let _fresh = attach_lock_for("unit-test-attach-lock-target-c");
        let locks = attach_locks_pool().lock().unwrap();
        assert!(!locks.contains_key(target_a));
        assert!(!locks.contains_key(target_b));
    }

    #[test]
    fn poll_cancellable_rx_aborts_promptly_on_cancel_and_completes_when_ready() {
        let cancel = Arc::new(AtomicBool::new(true));
        let (_tx1, rx1) = mpsc::channel();
        assert!(matches!(
            poll_cancellable_rx(&rx1, &cancel, Instant::now() + Duration::from_secs(5)),
            EvalWaitOutcome::Cancelled
        ));

        let cancel2 = Arc::new(AtomicBool::new(false));
        let (tx2, rx2) = mpsc::channel();
        let cancel2_bg = Arc::clone(&cancel2);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            cancel2_bg.store(true, Ordering::Release);
            let _keep_tx_alive = tx2;
            thread::sleep(Duration::from_millis(200));
        });
        let started = Instant::now();
        let outcome = poll_cancellable_rx(&rx2, &cancel2, Instant::now() + Duration::from_secs(5));
        assert!(matches!(outcome, EvalWaitOutcome::Cancelled));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "cancel wait took too long: {:?}",
            started.elapsed()
        );
        t.join().unwrap();

        let cancel3 = AtomicBool::new(false);
        let (tx3, rx3) = mpsc::channel();
        tx3.send(Ok(json!({ "result": { "value": 42 } }))).unwrap();
        match poll_cancellable_rx(&rx3, &cancel3, Instant::now() + Duration::from_secs(5)) {
            EvalWaitOutcome::Completed(Ok(val)) => assert_eq!(val["result"]["value"], 42),
            _ => panic!("expected completed result"),
        }
    }

    #[test]
    fn secret_field_check_covers_textarea_autocomplete() {
        let secret_textarea = json!({
            "nodeName": "TEXTAREA",
            "backendNodeId": 99,
            "attributes": ["autocomplete", "one-time-code"]
        });
        assert!(is_secret_field(&secret_textarea));
        let plain_textarea = json!({
            "nodeName": "TEXTAREA",
            "backendNodeId": 100,
            "attributes": ["autocomplete", "street-address"]
        });
        assert!(!is_secret_field(&plain_textarea));
    }

    #[test]
    fn page_read_js_walks_same_origin_frames_and_truncates_output() {
        assert!(READ_PAGE_JS.contains("depth < 3"));
        assert!(READ_PAGE_JS.contains("getElementsByTagName('iframe')"));
        assert!(READ_PAGE_JS.contains("getElementsByTagName('frame')"));
        assert!(READ_PAGE_JS.contains("f.contentDocument"));
        assert!(READ_PAGE_JS.contains("[frame: "));

        let short = format_read_output(&json!({
            "title": "Demo",
            "url": "https://example.test",
            "text": "  top\n\nchild  "
        }));
        assert_eq!(short, "Demo\nhttps://example.test\n\ntop\n\nchild");

        let long_text = "a".repeat(MAX_READ + 25);
        let truncated = format_read_output(&json!({
            "title": "Long",
            "url": "https://example.test/long",
            "text": long_text
        }));
        assert!(truncated.contains("\n… (the page goes on; this is the first part of it)"));
        assert!(truncated.starts_with("Long\nhttps://example.test/long\n\n"));
        let body = truncated.split("\n\n").nth(1).unwrap();
        let prefix = body.split('\n').next().unwrap();
        assert_eq!(prefix.chars().count(), MAX_READ);
    }
}
