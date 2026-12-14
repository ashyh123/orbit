//! DevTools session pooling, lifecycle, dialogs, file uploads, and raw CDP.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex, OnceLock, Weak,
    },
    thread,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use gpui_cef::devtools::{DevToolsFfi, Session};
use serde_json::{json, Value};

use crate::{
    events::{dispatch_devtools_event, seed_frame_state, TabState},
    lock_mutex,
    snapshot::renderer_call,
    Page, PendingFileChooser, Trouble, ANSWER,
};

pub(crate) enum Transport {
    Ffi(Arc<DevToolsFfi>),
    Pipe(Session),
}

pub(crate) struct TabSession {
    pub(crate) id: u64,
    pub(crate) transport: Transport,
    pub(crate) state: Arc<(Mutex<TabState>, Condvar)>,
}

impl TabSession {
    pub(crate) fn is_dead(&self) -> bool {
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

    pub(crate) fn is_pipe(&self) -> bool {
        matches!(self.transport, Transport::Pipe(_))
    }

    pub(crate) fn call_on(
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

    pub(crate) fn mark_dead(&self) {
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
    pub(crate) fn call_pipeline_dialog_aware(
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

fn sessions_pool() -> &'static Mutex<HashMap<String, Arc<TabSession>>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn attach_locks_pool() -> &'static Mutex<HashMap<String, Weak<Mutex<()>>>> {
    ATTACH_LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn attach_lock_for(target: &str) -> Arc<Mutex<()>> {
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

pub(crate) fn evict_if_same(target: &str, session_id: u64) {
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

pub(crate) fn is_session_dead_error(message: &str) -> bool {
    const DEAD_SIGNS: &[&str] = &[
        "the page went away",
        "Session with given id not found",
        "Target closed",
        "Connection closed",
        "Broken pipe",
    ];
    DEAD_SIGNS.iter().any(|sign| message.contains(sign))
}

/// A failure of a command that names an element: most often because the
/// element has gone from the page.
pub(crate) fn gone_or_failed(message: String) -> Trouble {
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

impl Page {
    pub(crate) fn lock_state(&self) -> std::sync::MutexGuard<'_, TabState> {
        lock_mutex(&self.session.state.0)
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

    pub(crate) fn with_state(&self, change: impl FnOnce(&mut TabState)) {
        change(&mut self.lock_state());
    }

    pub(crate) fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.call_on_timeout(None, method, params, ANSWER)
    }

    pub(crate) fn call_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.call_on_timeout(None, method, params, timeout)
    }

    pub(crate) fn call_on(
        &self,
        child_session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.call_on_timeout(child_session, method, params, ANSWER)
    }

    pub(crate) fn call_on_timeout(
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

    pub(crate) fn resolve_oopif_session(&self, frame_id: &str, frame_url: &str) -> Option<String> {
        let st = self.lock_state();
        st.resolve_oopif_session(frame_id, frame_url)
    }

    /// One of the fixed questions this file asks a page.
    pub(crate) fn ask(&self, expression: &str) -> Result<Value, String> {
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
}
