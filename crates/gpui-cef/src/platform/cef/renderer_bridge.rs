//! Per-tab browser-to-renderer IPC bridge for fast-path DOM extraction and
//! interaction over CEF `ProcessMessage` + `SharedMemoryRegion`.
//!
//! Calls block the invoking background thread and post dispatch tasks to CEF's
//! UI thread (`ThreadId::UI`) with an immediate `pump::schedule(0.)` wakeup.
//! Incoming replies on the GPUI/CEF main thread decode only the 12-byte
//! shared-memory header (or fallback argument strings) in O(1) — zero JSON
//! parsing on the main thread.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

use cef::{
    rc::Rc as _, wrap_task, Browser, CefString, CefStringList, CefStringUtf16, Frame, ImplBrowser,
    ImplFrame, ImplListValue, ImplProcessMessage, ImplSharedMemoryRegion, ImplTask, ProcessId,
    ProcessMessage, Task, ThreadId, WrapTask,
};

pub use crate::FramePayload;

/// Browser -> Renderer request message name.
const MSG_REQ: &str = "orbit.agent.req";
/// Renderer -> Browser response message name.
const MSG_RES: &str = "orbit.agent.res";
/// Renderer -> Browser dirty notification message name.
const MSG_DIRTY: &str = "orbit.agent.dirty";

/// Shared-memory reply binary header:
/// `[req_id: u64 LE (8 bytes)][payload_len: u32 LE (4 bytes)][utf8 json bytes]`.
const SHM_HEADER_LEN: usize = 12;

/// Once the main frame has replied in [`RendererBridge::request_all_frames`],
/// wait at most this long for slow subframes before returning partial results.
const SUBFRAME_GRACE: Duration = Duration::from_millis(80);

/// Decodes a shared-memory reply buffer laid out as:
/// `[req_id: u64 LE][payload_len: u32 LE][utf8 json bytes]`.
pub(crate) fn decode_shm_payload(buf: &[u8]) -> Option<(u64, Vec<u8>)> {
    if buf.len() < SHM_HEADER_LEN {
        return None;
    }
    let req_id = u64::from_le_bytes(buf[0..8].try_into().ok()?);
    let payload_len = u32::from_le_bytes(buf[8..12].try_into().ok()?) as usize;
    let end = SHM_HEADER_LEN.checked_add(payload_len)?;
    if end > buf.len() {
        return None;
    }
    Some((req_id, buf[SHM_HEADER_LEN..end].to_vec()))
}

/// Returns whether a frame URL is a web document eligible for multi-frame
/// broadcast queries.
fn is_web_frame_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url == "about:blank"
}

/// Filters frames for [`RendererBridge::request_all_frames`]: always include
/// the main frame (if valid), and include subframes with `http://`, `https://`,
/// or `about:blank` URLs.
fn should_query_frame(is_main: bool, url: &str) -> bool {
    is_main || is_web_frame_url(url)
}

/// Builds an `"orbit.agent.req"` process message with `(req_id, op, params_json)`.
fn build_request_message(req_id: u64, op: &str, params_json: &str) -> Option<ProcessMessage> {
    let message = cef::process_message_create(Some(&CefString::from(MSG_REQ)))?;
    let args = message.argument_list()?;
    let req_id_str = req_id.to_string();
    args.set_string(0, Some(&CefString::from(req_id_str.as_str())));
    args.set_string(1, Some(&CefString::from(op)));
    args.set_string(2, Some(&CefString::from(params_json)));
    Some(message)
}

/// Decodes `(req_id, bytes)` from an `"orbit.agent.res"` message in O(1) with
/// zero JSON parsing. Prefers the shared-memory region and falls back to
/// `argument_list` (`[req_id_str, json_str]`).
fn decode_response_message(message: &ProcessMessage) -> Option<(u64, Vec<u8>)> {
    if let Some(region) = message.shared_memory_region() {
        if region.is_valid() != 0 {
            let size = region.size();
            let ptr = region.memory();
            if !ptr.is_null() && size >= SHM_HEADER_LEN {
                // SAFETY: `region` is valid for the duration of this call and
                // `ptr` points to a readable mapping of `size` bytes.
                let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) };
                if let Some(decoded) = decode_shm_payload(slice) {
                    return Some(decoded);
                }
            }
        }
    }

    let args = message.argument_list()?;
    if args.size() < 2 {
        return None;
    }
    let req_id_str = CefStringUtf16::from(&args.string(0)).to_string();
    let req_id = req_id_str.parse::<u64>().ok()?;
    let json_str = CefStringUtf16::from(&args.string(1)).to_string();
    Some((req_id, json_str.into_bytes()))
}

struct PendingState {
    /// Expected number of replies once the UI-thread dispatch task finishes.
    expected: Option<usize>,
    /// Collected frame payloads.
    results: Vec<FramePayload>,
    /// Timestamp when the main frame's reply arrived (starts the subframe grace window).
    main_replied_at: Option<Instant>,
    /// Terminal error if dispatch failed or the browser closed.
    error: Option<String>,
}

struct PendingRequest {
    state: Mutex<PendingState>,
    cvar: Condvar,
}

impl PendingRequest {
    fn new() -> Self {
        Self {
            state: Mutex::new(PendingState {
                expected: None,
                results: Vec::new(),
                main_replied_at: None,
                error: None,
            }),
            cvar: Condvar::new(),
        }
    }

    fn set_expected(&self, expected: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.expected = Some(expected);
        self.cvar.notify_all();
    }

    fn deliver(&self, payload: FramePayload) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if payload.is_main && state.main_replied_at.is_none() {
            state.main_replied_at = Some(Instant::now());
        }
        state.results.push(payload);
        self.cvar.notify_all();
    }

    fn fail(&self, message: String) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.error.is_none() {
            state.error = Some(message);
        }
        self.cvar.notify_all();
    }

    fn wait_all(&self, timeout: Duration, grace: Duration) -> Result<Vec<FramePayload>, String> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());

        loop {
            if let Some(err) = state.error.take() {
                return Err(err);
            }
            if let Some(expected) = state.expected {
                if state.results.len() >= expected {
                    break;
                }
            }

            let effective = match state.main_replied_at {
                Some(main_at) => deadline.min(main_at + grace),
                None => deadline,
            };
            let now = Instant::now();
            if now >= effective {
                break;
            }
            let (guard, _) = self
                .cvar
                .wait_timeout(state, effective - now)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }

        if state.results.is_empty() {
            if let Some(err) = state.error.take() {
                return Err(err);
            }
            return Err(format!(
                "renderer request timed out after {}ms",
                timeout.as_millis()
            ));
        }

        let mut results = std::mem::take(&mut state.results);
        results.sort_by(|a, b| {
            b.is_main
                .cmp(&a.is_main)
                .then_with(|| a.frame_id.cmp(&b.frame_id))
        });
        Ok(results)
    }

    fn wait_single(&self, timeout: Duration) -> Result<FramePayload, String> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());

        loop {
            if !state.results.is_empty() {
                return Ok(state.results.remove(0));
            }
            if let Some(err) = state.error.take() {
                return Err(err);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(format!(
                    "renderer frame request timed out after {}ms",
                    timeout.as_millis()
                ));
            }
            let (guard, _) = self
                .cvar
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }
    }
}

wrap_task! {
    struct DispatchAllFramesTask {
        browser: Browser,
        req_id: u64,
        op: Arc<str>,
        params_json: Arc<str>,
        pending: Arc<PendingRequest>,
    }

    impl Task {
        fn execute(&self) {
            let mut id_list = CefStringList::new();
            self.browser.frame_identifiers(Some(&mut id_list));
            let ids = super::handlers::strings(&id_list);

            let mut frames: Vec<Frame> = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(frame) = self.browser.frame_by_identifier(Some(&CefString::from(id.as_str()))) {
                    if frame.is_valid() == 0 {
                        continue;
                    }
                    let is_main = frame.is_main() != 0;
                    let url = CefStringUtf16::from(&frame.url()).to_string();
                    if should_query_frame(is_main, &url) {
                        frames.push(frame);
                    }
                }
            }

            if frames.is_empty() {
                if let Some(main) = self.browser.main_frame() {
                    if main.is_valid() != 0 {
                        frames.push(main);
                    }
                }
            }

            if frames.is_empty() {
                self.pending.fail("no valid frames available".to_string());
                return;
            }

            let mut outgoing: Vec<(Frame, ProcessMessage)> = Vec::with_capacity(frames.len());
            for frame in frames {
                if let Some(msg) = build_request_message(self.req_id, &self.op, &self.params_json) {
                    outgoing.push((frame, msg));
                }
            }

            if outgoing.is_empty() {
                self.pending
                    .fail("failed to allocate CEF process messages".to_string());
                return;
            }

            self.pending.set_expected(outgoing.len());
            for (frame, mut msg) in outgoing {
                frame.send_process_message(ProcessId::RENDERER, Some(&mut msg));
            }
        }
    }
}

wrap_task! {
    struct DispatchSingleFrameTask {
        browser: Browser,
        frame_id: Arc<str>,
        req_id: u64,
        op: Arc<str>,
        params_json: Arc<str>,
        pending: Arc<PendingRequest>,
    }

    impl Task {
        fn execute(&self) {
            let frame = if self.frame_id.is_empty() {
                self.browser.main_frame()
            } else {
                self.browser
                    .frame_by_identifier(Some(&CefString::from(self.frame_id.as_ref())))
            };
            let Some(frame) = frame.filter(|f| f.is_valid() != 0) else {
                self.pending.fail(format!(
                    "target frame {:?} not found or invalid",
                    self.frame_id
                ));
                return;
            };
            let Some(mut msg) = build_request_message(self.req_id, &self.op, &self.params_json)
            else {
                self.pending
                    .fail("failed to allocate CEF process message".to_string());
                return;
            };
            self.pending.set_expected(1);
            frame.send_process_message(ProcessId::RENDERER, Some(&mut msg));
        }
    }
}

/// Per-tab direct browser-to-renderer IPC bridge.
///
/// Safe to share across background threads (`Send + Sync`). Requests are
/// dispatched on CEF's UI thread and replies are delivered via `Condvar`
/// without parsing JSON on the GPUI main thread.
pub struct RendererBridge {
    browser: Mutex<Option<Browser>>,
    dirty_epoch: AtomicU64,
    /// Popups this tab's pages have asked for (`on_before_popup`). A page's
    /// `window.open` and `target=_blank` links reach the browser through a
    /// synchronous IPC, so the count has already moved by the time the input
    /// event that caused them is acknowledged.
    popup_requests: AtomicU64,
    next_req_id: AtomicU64,
    pending: Mutex<HashMap<u64, Arc<PendingRequest>>>,
}

impl RendererBridge {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            browser: Mutex::new(None),
            dirty_epoch: AtomicU64::new(0),
            popup_requests: AtomicU64::new(0),
            next_req_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
        })
    }

    /// Binds the CEF [`Browser`] handle once created (`on_after_created`).
    pub(crate) fn set_browser(&self, browser: Browser) {
        *self.browser.lock().unwrap_or_else(|e| e.into_inner()) = Some(browser);
    }

    /// Releases the CEF [`Browser`] handle on close (`on_before_close`) and
    /// fails any in-flight requests so callers wake up immediately.
    pub(crate) fn clear_browser(&self) {
        let _ = self
            .browser
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let in_flight: Vec<Arc<PendingRequest>> = {
            let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, req)| req).collect()
        };
        for req in in_flight {
            req.fail("browser closed".to_string());
        }
    }

    /// Returns the monotonically increasing DOM/navigation dirty counter.
    pub fn dirty_epoch(&self) -> u64 {
        self.dirty_epoch.load(Ordering::Acquire)
    }

    /// Increments the dirty counter and returns the new epoch.
    pub fn bump_dirty(&self) -> u64 {
        self.dirty_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// How many popups this tab's pages have asked for so far.
    pub fn popup_requests(&self) -> u64 {
        self.popup_requests.load(Ordering::Acquire)
    }

    /// Counts a popup request; called from `on_before_popup`.
    pub(crate) fn note_popup_request(&self) {
        self.popup_requests.fetch_add(1, Ordering::AcqRel);
    }

    /// Broadcasts an `"orbit.agent.req"` message to all valid web frames in
    /// this tab and collects their replies.
    ///
    /// Returns early once all `N` frames have replied, or 80ms after the main
    /// frame replies (capped at `timeout`). Results are sorted with the main
    /// frame first, followed by subframes ordered by `frame_id`.
    ///
    /// Blocks the calling thread; must be called off the GPUI/CEF main thread.
    pub fn request_all_frames(
        &self,
        op: &str,
        params_json: &str,
        timeout: Duration,
    ) -> Result<Vec<FramePayload>, String> {
        let browser = self
            .browser
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "browser is not attached".to_string())?;

        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let pending = Arc::new(PendingRequest::new());
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req_id, pending.clone());

        let mut task = DispatchAllFramesTask::new(
            browser,
            req_id,
            Arc::<str>::from(op),
            Arc::<str>::from(params_json),
            pending.clone(),
        );
        if cef::post_task(ThreadId::UI, Some(&mut task)) == 0 {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&req_id);
            return Err("failed to post renderer request to CEF UI thread".to_string());
        }
        super::pump::schedule(0.);

        let result = pending.wait_all(timeout, SUBFRAME_GRACE);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&req_id);
        result
    }

    /// Sends an `"orbit.agent.req"` message to a single frame (`frame_id`, or
    /// the main frame when `frame_id` is empty) and waits up to `timeout`.
    ///
    /// Blocks the calling thread; must be called off the GPUI/CEF main thread.
    pub fn request_frame(
        &self,
        frame_id: &str,
        op: &str,
        params_json: &str,
        timeout: Duration,
    ) -> Result<FramePayload, String> {
        let browser = self
            .browser
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "browser is not attached".to_string())?;

        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let pending = Arc::new(PendingRequest::new());
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req_id, pending.clone());

        let mut task = DispatchSingleFrameTask::new(
            browser,
            Arc::<str>::from(frame_id),
            req_id,
            Arc::<str>::from(op),
            Arc::<str>::from(params_json),
            pending.clone(),
        );
        if cef::post_task(ThreadId::UI, Some(&mut task)) == 0 {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&req_id);
            return Err("failed to post renderer frame request to CEF UI thread".to_string());
        }
        super::pump::schedule(0.);

        let result = pending.wait_single(timeout);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&req_id);
        result
    }

    /// Handles an incoming renderer -> browser `ProcessMessage` on the CEF UI
    /// thread. Returns `true` if the message belonged to this bridge.
    pub(crate) fn on_message_received(
        &self,
        frame: &mut Frame,
        message: &mut ProcessMessage,
    ) -> bool {
        let name = CefStringUtf16::from(&message.name()).to_string();
        match name.as_str() {
            MSG_DIRTY => {
                self.bump_dirty();
                true
            }
            MSG_RES => {
                if let Some((req_id, bytes)) = decode_response_message(message) {
                    let payload = FramePayload {
                        frame_id: CefStringUtf16::from(&frame.identifier()).to_string(),
                        is_main: frame.is_main() != 0,
                        url: CefStringUtf16::from(&frame.url()).to_string(),
                        bytes,
                    };
                    self.deliver_payload(req_id, payload);
                }
                true
            }
            _ => false,
        }
    }

    fn deliver_payload(&self, req_id: u64, payload: FramePayload) {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&req_id)
            .cloned();
        if let Some(pending) = pending {
            pending.deliver(payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn renderer_bridge_is_send_sync() {
        assert_send_sync::<RendererBridge>();
    }

    #[test]
    fn decode_shm_payload_valid_and_invalid_headers() {
        let json = br#"{"ok":true,"nodes":[1,2,3]}"#;
        let mut buf = Vec::with_capacity(SHM_HEADER_LEN + json.len() + 4);
        buf.extend_from_slice(&42u64.to_le_bytes());
        buf.extend_from_slice(&(json.len() as u32).to_le_bytes());
        buf.extend_from_slice(json);
        // Trailing slack bytes in the shared-memory page should be ignored.
        buf.extend_from_slice(&[0u8; 4]);

        let (req_id, payload) = decode_shm_payload(&buf).expect("valid shm payload");
        assert_eq!(req_id, 42);
        assert_eq!(payload, json);

        // Empty payload is valid.
        let mut empty = Vec::new();
        empty.extend_from_slice(&7u64.to_le_bytes());
        empty.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode_shm_payload(&empty), Some((7, Vec::new())));

        // Truncated header.
        assert_eq!(decode_shm_payload(&buf[..11]), None);

        // Declared payload_len exceeds buffer length.
        let mut truncated = Vec::new();
        truncated.extend_from_slice(&99u64.to_le_bytes());
        truncated.extend_from_slice(&100u32.to_le_bytes());
        truncated.extend_from_slice(b"short");
        assert_eq!(decode_shm_payload(&truncated), None);

        // Overflowing payload_len.
        let mut overflow = Vec::new();
        overflow.extend_from_slice(&1u64.to_le_bytes());
        overflow.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode_shm_payload(&overflow), None);
    }

    #[test]
    fn popup_requests_count_each_request() {
        let bridge = RendererBridge::new();
        assert_eq!(bridge.popup_requests(), 0);
        bridge.note_popup_request();
        bridge.note_popup_request();
        assert_eq!(bridge.popup_requests(), 2);
    }

    #[test]
    fn dirty_epoch_increments_monotonically() {
        let bridge = RendererBridge::new();
        assert_eq!(bridge.dirty_epoch(), 0);
        assert_eq!(bridge.bump_dirty(), 1);
        assert_eq!(bridge.bump_dirty(), 2);
        assert_eq!(bridge.dirty_epoch(), 2);
    }

    #[test]
    fn web_frame_filter_rules() {
        assert!(should_query_frame(true, "chrome://settings"));
        assert!(should_query_frame(false, "https://example.com/a"));
        assert!(should_query_frame(false, "http://localhost:8080/"));
        assert!(should_query_frame(false, "about:blank"));
        assert!(!should_query_frame(false, "chrome-extension://abc/bg.html"));
        assert!(!should_query_frame(false, "devtools://devtools/bundled"));
    }

    #[test]
    fn multi_frame_completion_sorts_main_first_then_subframes_by_id() {
        let pending = Arc::new(PendingRequest::new());
        pending.set_expected(3);

        let waiter = pending.clone();
        let handle =
            std::thread::spawn(move || waiter.wait_all(Duration::from_secs(1), SUBFRAME_GRACE));

        // Deliver subframes out of order, then main frame last.
        pending.deliver(FramePayload {
            frame_id: "frame-b".into(),
            is_main: false,
            url: "https://sub.example/b".into(),
            bytes: b"{\"f\":\"b\"}".to_vec(),
        });
        pending.deliver(FramePayload {
            frame_id: "frame-a".into(),
            is_main: false,
            url: "https://sub.example/a".into(),
            bytes: b"{\"f\":\"a\"}".to_vec(),
        });
        pending.deliver(FramePayload {
            frame_id: "frame-z".into(),
            is_main: true,
            url: "https://example.com/".into(),
            bytes: b"{\"f\":\"main\"}".to_vec(),
        });

        let results = handle.join().unwrap().expect("all frames completed");
        assert_eq!(results.len(), 3);
        assert!(results[0].is_main);
        assert_eq!(results[0].frame_id, "frame-z");
        assert!(!results[1].is_main);
        assert_eq!(results[1].frame_id, "frame-a");
        assert!(!results[2].is_main);
        assert_eq!(results[2].frame_id, "frame-b");
    }

    #[test]
    fn multi_frame_returns_early_after_main_plus_grace_when_subframe_stalls() {
        let pending = Arc::new(PendingRequest::new());
        pending.set_expected(2);

        let waiter = pending.clone();
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            waiter.wait_all(Duration::from_secs(2), Duration::from_millis(60))
        });

        std::thread::sleep(Duration::from_millis(10));
        pending.deliver(FramePayload {
            frame_id: "main".into(),
            is_main: true,
            url: "https://example.com/".into(),
            bytes: b"{}".to_vec(),
        });

        let results = handle
            .join()
            .unwrap()
            .expect("should return main frame after grace");
        let elapsed = started.elapsed();
        assert_eq!(results.len(), 1);
        assert!(results[0].is_main);
        assert!(
            elapsed < Duration::from_millis(500),
            "expected early return after grace, took {elapsed:?}"
        );
    }

    #[test]
    fn clear_browser_wakes_and_fails_pending_requests() {
        let bridge = RendererBridge::new();
        let pending = Arc::new(PendingRequest::new());
        bridge.pending.lock().unwrap().insert(77, pending.clone());

        let handle = std::thread::spawn(move || pending.wait_single(Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(10));
        bridge.clear_browser();

        let err = handle.join().unwrap().unwrap_err();
        assert_eq!(err, "browser closed");
    }
}
