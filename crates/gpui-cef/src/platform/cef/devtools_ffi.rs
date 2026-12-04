//! Per-tab in-process CEF FFI DevTools transport.
//!
//! Unlike [`super::devtools_pipe`], which multiplexes every tab through the
//! single process-wide FD 3/4 pipe, [`DevToolsFfi`] attaches one persistent
//! `DevToolsMessageObserver` directly to a tab's `BrowserHost` and parses
//! incoming CDP JSON on a dedicated per-tab background thread:
//! - Zero JSON parsing on the GPUI / CEF main thread (`on_dev_tools_message`
//!   only copies raw bytes into an `mpsc::Sender<Vec<u8>>` and returns `1`).
//! - Zero head-of-line blocking across tabs.
//! - Supports both root-tab calls/events (`session_id = None`) and flattened
//!   child OOPIF sessions (`session_id = Some(child_id)`).

use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

use cef::{
    rc::Rc as _, wrap_dev_tools_message_observer, wrap_task, Browser, BrowserHost,
    DevToolsMessageObserver, ImplBrowser, ImplBrowserHost, ImplDevToolsMessageObserver, ImplTask,
    Registration, Task, ThreadId, WrapDevToolsMessageObserver, WrapTask,
};
use serde_json::{json, Value};

use crate::devtools_router::{Event, Router, ROOT_SESSION, SESSION_ENDED};

/// How long input in flight keeps the pump sending catch-up begin-frames. A
/// page held by a dialog never answers its input; this stops the pump
/// spinning for it.
const INPUT_URGENT: Duration = Duration::from_millis(250);

/// `Input.*` commands sent to a tab and not yet answered.
///
/// An off-screen page draws only when the pump sends it a begin-frame, and
/// Chromium holds pointer moves for the next frame, so input waits on the
/// pump's frame pace. The pump reads this to send frames at its catch-up pace
/// while input is waiting (see `pump::tick_off_screen`).
#[derive(Default)]
pub(crate) struct InputInFlight {
    pending: AtomicU32,
    since: Mutex<Option<Instant>>,
}

impl InputInFlight {
    fn begin(&self) -> InputGuard<'_> {
        if self.pending.fetch_add(1, Ordering::AcqRel) == 0 {
            *self.since.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        InputGuard(self)
    }

    /// Whether input is waiting on the page, and has not been for so long
    /// that it is plainly held up by something other than frames.
    pub(crate) fn urgent(&self) -> bool {
        self.pending.load(Ordering::Acquire) > 0
            && self
                .since
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|since| since.elapsed() < INPUT_URGENT)
    }
}

/// Ends one input's time in flight when its call returns, however it does.
struct InputGuard<'a>(&'a InputInFlight);

impl Drop for InputGuard<'_> {
    fn drop(&mut self) {
        self.0.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Per-tab in-process DevTools client backed by CEF's `BrowserHost` FFI.
///
/// Safe to share across background threads (`Send + Sync`). Commands are posted
/// to CEF's UI thread via `cef::post_task(ThreadId::UI, ...)` and responses /
/// events are parsed on a per-tab background thread.
pub struct DevToolsFfi {
    browser: Mutex<Option<Browser>>,
    router: Arc<Router>,
    next_id: AtomicU64,
    alive: AtomicBool,
    input: Arc<InputInFlight>,
}

wrap_dev_tools_message_observer! {
    struct FfiDevToolsObserver {
        tx: mpsc::Sender<Vec<u8>>,
        ffi: Arc<DevToolsFfi>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_message(
            &self,
            _browser: Option<&mut Browser>,
            message: Option<&[u8]>,
        ) -> ::std::os::raw::c_int {
            if let Some(bytes) = message {
                let _ = self.tx.send(bytes.to_vec());
            }
            // Returning 1 tells CEF we consumed the raw message, skipping
            // main-thread JSON parsing and `on_dev_tools_method_result` /
            // `on_dev_tools_event` dispatch for this observer.
            1
        }

        fn on_dev_tools_agent_detached(&self, _browser: Option<&mut Browser>) {
            self.ffi.mark_dead();
        }
    }
}

wrap_task! {
    struct SendDevToolsMessageTask {
        browser: Browser,
        bytes: Arc<Vec<u8>>,
        router: Arc<Router>,
        id: u64,
    }

    impl Task {
        fn execute(&self) {
            let sent = self
                .browser
                .host()
                .map(|host| host.send_dev_tools_message(Some(&self.bytes)))
                .unwrap_or(0);
            if sent == 0 {
                self.router
                    .fail(self.id, "CEF refused to send DevTools message".to_string());
            }
        }
    }
}

/// Runs on the per-tab parser thread, decoding raw CDP JSON frames off the
/// main thread and dispatching them into `router`.
fn run_parser_loop(rx: mpsc::Receiver<Vec<u8>>, router: &Router) {
    while let Ok(bytes) = rx.recv() {
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(message) => router.handle(&message),
            Err(err) => log::warn!("unreadable message from CEF DevTools FFI: {err}"),
        }
    }
}

impl DevToolsFfi {
    /// Attaches a persistent `DevToolsMessageObserver` to `host` and spawns
    /// the per-tab background JSON parser thread. Returns the [`DevToolsFfi`]
    /// handle and the CEF [`Registration`] that keeps the observer alive.
    pub(crate) fn attach(
        browser: Browser,
        host: &BrowserHost,
        input: Arc<InputInFlight>,
    ) -> Option<(Arc<Self>, Registration)> {
        let router = Arc::new(Router::default());
        let (tx, rx) = mpsc::channel::<Vec<u8>>();

        let parser_router = router.clone();
        let thread_name = format!("devtools-ffi-{}", browser.identifier());
        if let Err(err) = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || run_parser_loop(rx, &parser_router))
        {
            log::error!("failed to spawn DevTools FFI parser thread: {err}");
            return None;
        }

        let ffi = Arc::new(Self {
            browser: Mutex::new(Some(browser)),
            router,
            next_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            input,
        });

        let mut observer = FfiDevToolsObserver::new(tx, ffi.clone());
        let registration = host.add_dev_tools_message_observer(Some(&mut observer))?;
        Some((ffi, registration))
    }

    /// Marks this tab's DevTools connection dead, releases the browser handle,
    /// fails any pending calls, and closes all event streams.
    pub(crate) fn mark_dead(&self) {
        if self.alive.swap(false, Ordering::AcqRel) {
            let _ = self
                .browser
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            self.router.end_all();
        }
    }

    /// Whether the underlying browser and DevTools agent are still attached.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Sends a CDP command to this tab (or a flattened child session when
    /// `session_id` is `Some`) and waits up to `timeout` for its answer.
    ///
    /// Blocks the calling thread; must be called off the GPUI/CEF main thread.
    pub fn call(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if !self.is_alive() {
            return Err(SESSION_ENDED.to_string());
        }
        let browser = self
            .browser
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| SESSION_ENDED.to_string())?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let answer_rx = self.router.expect(id, session_id);

        let mut command = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            command["sessionId"] = Value::String(sid.to_string());
        }
        let bytes = match serde_json::to_vec(&command) {
            Ok(bytes) => Arc::new(bytes),
            Err(err) => {
                self.router.forget(id);
                return Err(err.to_string());
            }
        };

        // Held until the answer comes, so the pump keeps frames coming for it.
        let _input = method.starts_with("Input.").then(|| self.input.begin());
        let mut task = SendDevToolsMessageTask::new(browser, bytes, self.router.clone(), id);
        if cef::post_task(ThreadId::UI, Some(&mut task)) == 0 {
            self.router.forget(id);
            return Err("failed to post DevTools message to CEF UI thread".to_string());
        }
        // Wake the external message pump immediately so CEF drains the UI task
        // queue without waiting for the next regular tick.
        super::pump::schedule(0.);

        let answer = answer_rx
            .recv_timeout(timeout)
            .map_err(|_| format!("{method} timed out"));
        if answer.is_err() {
            self.router.forget(id);
        }
        answer?
    }

    /// Subscribes to CDP events for this tab (`session_id = None`) or a
    /// flattened child session (`session_id = Some(child_id)`).
    ///
    /// The returned receiver closes automatically when the session detaches or
    /// the tab closes.
    pub fn events(&self, session_id: Option<&str>) -> mpsc::Receiver<Event> {
        if !self.is_alive() {
            let (_tx, rx) = mpsc::channel();
            return rx;
        }
        self.router.subscribe(session_id.unwrap_or(ROOT_SESSION))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn input_in_flight_counts_until_every_guard_drops() {
        let input = super::InputInFlight::default();
        assert!(!input.urgent());
        let first = input.begin();
        let second = input.begin();
        assert!(input.urgent());
        drop(first);
        assert!(input.urgent());
        drop(second);
        assert!(!input.urgent());
    }

    #[test]
    fn input_held_up_too_long_stops_being_urgent() {
        let input = super::InputInFlight::default();
        let _held = input.begin();
        *input.since.lock().unwrap() = Some(
            std::time::Instant::now() - super::INPUT_URGENT - std::time::Duration::from_millis(1),
        );
        assert!(!input.urgent());
    }

    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn devtools_ffi_is_send_sync() {
        assert_send_sync::<DevToolsFfi>();
    }

    #[test]
    fn parser_thread_routes_root_and_child_sessions_and_answers() {
        let router = Arc::new(Router::default());
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let parser_router = router.clone();
        let handle = std::thread::spawn(move || run_parser_loop(rx, &parser_router));

        let root_events = router.subscribe(ROOT_SESSION);
        let child_events = router.subscribe("child-1");
        let root_call = router.expect(1, None);
        let child_call = router.expect(2, Some("child-1"));

        // Send a root event (no sessionId).
        tx.send(
            serde_json::to_vec(&json!({
                "method": "Page.loadEventFired",
                "params": { "timestamp": 12.5 }
            }))
            .unwrap(),
        )
        .unwrap();

        // Send a child OOPIF event (with sessionId).
        tx.send(
            serde_json::to_vec(&json!({
                "sessionId": "child-1",
                "method": "Runtime.consoleAPICalled",
                "params": { "type": "log" }
            }))
            .unwrap(),
        )
        .unwrap();

        // Send answers to both calls.
        tx.send(serde_json::to_vec(&json!({ "id": 1, "result": { "root": true } })).unwrap())
            .unwrap();
        tx.send(
            serde_json::to_vec(&json!({
                "id": 2,
                "sessionId": "child-1",
                "result": { "child": true }
            }))
            .unwrap(),
        )
        .unwrap();

        let timeout = Duration::from_secs(1);
        let ev_root = root_events.recv_timeout(timeout).unwrap();
        assert_eq!(ev_root.method, "Page.loadEventFired");
        assert_eq!(ev_root.params["timestamp"], 12.5);

        let ev_child = child_events.recv_timeout(timeout).unwrap();
        assert_eq!(ev_child.method, "Runtime.consoleAPICalled");
        assert_eq!(ev_child.params["type"], "log");

        assert_eq!(
            root_call.recv_timeout(timeout).unwrap(),
            Ok(json!({ "root": true }))
        );
        assert_eq!(
            child_call.recv_timeout(timeout).unwrap(),
            Ok(json!({ "child": true }))
        );

        // Detaching a child session ends only that child and also notifies root listeners.
        let pending_child = router.expect(3, Some("child-1"));
        let pending_root = router.expect(4, None);
        tx.send(
            serde_json::to_vec(&json!({
                "method": "Target.detachedFromTarget",
                "params": { "sessionId": "child-1" }
            }))
            .unwrap(),
        )
        .unwrap();

        assert_eq!(
            pending_child.recv_timeout(timeout).unwrap(),
            Err(SESSION_ENDED.to_string())
        );
        assert!(matches!(
            child_events.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        let detach_ev = root_events.recv_timeout(timeout).unwrap();
        assert_eq!(detach_ev.method, "Target.detachedFromTarget");

        // Ending all sessions fails root pending calls and closes root stream.
        router.end_all();
        assert_eq!(
            pending_root.recv_timeout(timeout).unwrap(),
            Err(SESSION_ENDED.to_string())
        );
        assert!(matches!(
            root_events.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));

        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn dead_devtools_ffi_fails_calls_and_returns_closed_event_stream() {
        let ffi = DevToolsFfi {
            browser: Mutex::new(None),
            router: Arc::new(Router::default()),
            next_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            input: Arc::default(),
        };
        assert!(ffi.is_alive());
        ffi.mark_dead();
        assert!(!ffi.is_alive());

        let err = ffi
            .call(None, "Page.reload", json!({}), Duration::from_millis(50))
            .unwrap_err();
        assert_eq!(err, SESSION_ENDED);

        let rx = ffi.events(None);
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}
