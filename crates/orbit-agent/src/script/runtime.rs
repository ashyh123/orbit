//! Embedded QuickJS-NG (`rquickjs`) session manager and per-session event loop.
//!
//! Each persistent script session owns a dedicated OS thread (`orbit-js-<name>`)
//! because `rquickjs::Runtime` and `rquickjs::Context` are `!Send`. Ephemeral
//! runs (`session: None`) execute directly on the caller thread and tear down
//! immediately upon completion.

use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    hash::{Hash, Hasher},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use base64::{
    alphabet::STANDARD as B64_ALPHABET,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
    Engine as _,
};
use rquickjs::{
    context::EvalOptions, Context, Ctx, Exception, Function, Runtime, Value as JsValue,
};
use serde_json::Value;

use crate::{
    client::Client,
    protocol::{code, Error},
};

use super::{
    host, located, transform, ScriptOutput, ScriptRequest, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS,
    SDK_JS,
};

const MEMORY_LIMIT_BYTES: usize = 128 * 1024 * 1024;
const MAX_STACK_SIZE_BYTES: usize = 2 * 1024 * 1024;

/// Bounds on what a failed run's error tells the model.
const MAX_ERROR_MESSAGE_CHARS: usize = 2_000;
const MAX_SOURCE_LINE_CHARS: usize = 200;
const MAX_LISTED_CALLS: usize = 12;

/// Default idle time-to-live for persistent script sessions (15 minutes).
pub const DEFAULT_SESSION_IDLE_TTL: Duration = Duration::from_secs(15 * 60);

/// Default maximum number of concurrent persistent script sessions.
pub const DEFAULT_MAX_SESSIONS: usize = 4;

fn monotonic_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Manages persistent and ephemeral QuickJS-NG script execution sessions.
pub struct SessionManager {
    sessions: Mutex<HashMap<String, SessionHandle>>,
    idle_ttl: Duration,
    max_sessions: usize,
    /// The first session name a connection's calls gave; see [`SessionManager::connection_session`].
    first_named: Mutex<Option<String>>,
}

struct SessionHandle {
    tx: mpsc::Sender<SessionCommand>,
    cancelled: Arc<AtomicBool>,
    last_used_ms: Arc<AtomicU64>,
    active_runs: Arc<AtomicUsize>,
    idle_expired: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

enum SessionCommand {
    Run {
        client: Arc<Client>,
        req: ScriptRequest,
        reply: mpsc::Sender<Result<ScriptOutput, Error>>,
        started: Arc<AtomicBool>,
    },
    Close,
}

enum Completion {
    Call {
        run_gen: u64,
        id: u64,
        outcome: Result<Value, Error>,
    },
}

struct InFlightCall {
    req_id: u64,
    deadline: Option<Instant>,
    method: String,
    timeout_secs: u64,
}

struct RunState {
    run_gen: u64,
    /// The file name this run's script is evaluated under, so its frames can
    /// be told apart from the SDK's and from earlier runs' in a stack.
    script_file: String,
    /// The Orbit calls this run made, oldest first.
    calls: Vec<CallRecord>,
    in_flight_calls: HashMap<u64, InFlightCall>,
    client: Option<Arc<Client>>,
    deadline: Instant,
    max_deadline: Instant,
    allow_human_wait_extend: bool,
    base_instant: Instant,
    deadline_ms: Arc<AtomicU64>,
    cancel: Option<Arc<AtomicBool>>,
    completion_tx: mpsc::Sender<Completion>,
    timers: Vec<(Instant, u64)>,
    logs: Vec<String>,
    unhandled_rejections: Vec<(u64, JsException)>,
}

enum RunFailure {
    /// The deadline passed; `trace` is the interrupted code's stack, if any.
    Timeout {
        trace: String,
    },
    Cancelled,
    /// The script failed; `trace` holds the stacks that may name its line.
    JsError {
        err: Error,
        trace: String,
    },
}

impl RunFailure {
    fn failed(message: impl Into<String>) -> Self {
        RunFailure::JsError {
            err: Error::new(code::FAILED, message),
            trace: String::new(),
        }
    }
}

/// The `site` sdk.js gives a call it makes on its own behalf.
const SDK_OWN_CALL: &str = "orbit:sdk";

/// One Orbit call a script made, kept to explain a failed run.
#[derive(Debug, Clone)]
struct CallRecord {
    id: u64,
    method: String,
    /// The script line that made the call, when its stack showed it.
    line: Option<usize>,
    outcome: CallOutcome,
    /// Made by the SDK on its own behalf (a click's settle), not by the
    /// script: left out of the calls a failure lists.
    own: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallOutcome {
    Pending,
    Done,
    Failed,
}

/// A JavaScript exception, as its message and its stack.
struct JsException {
    message: String,
    stack: String,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    /// Creates an empty session manager with [`DEFAULT_SESSION_IDLE_TTL`] and
    /// [`DEFAULT_MAX_SESSIONS`].
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_SESSION_IDLE_TTL, DEFAULT_MAX_SESSIONS)
    }

    /// Creates an empty session manager with custom idle TTL and max-session limits.
    pub fn with_limits(idle_ttl: Duration, max_sessions: usize) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            idle_ttl,
            max_sessions: max_sessions.max(1),
            first_named: Mutex::new(None),
        }
    }

    /// The session a connection's call runs in. Calls without a name share
    /// `default`, and so does the first name any call gives: agents often
    /// open a page with no name and go on with one (or the other way round),
    /// and would otherwise lose the variables they made. A second, different
    /// name is a session of its own, for work kept apart.
    pub fn connection_session(&self, requested: Option<String>, default: &str) -> String {
        let Some(name) = requested.filter(|n| n != default) else {
            return default.to_string();
        };
        let mut first = self
            .first_named
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match first.as_deref() {
            Some(seen) if seen == name => default.to_string(),
            Some(_) => name,
            None => {
                *first = Some(name);
                default.to_string()
            }
        }
    }

    /// Executes `req` against `client`, reusing or creating a persistent session
    /// thread when `req.session` is `Some`, or running in an ephemeral thread when `None`.
    pub fn run(&self, client: Arc<Client>, req: ScriptRequest) -> Result<ScriptOutput, Error> {
        if req.code.contains('\0') {
            return Err(Error::new(
                code::BAD_REQUEST,
                "Script code cannot contain NUL bytes.",
            ));
        }
        let Some(session_name) = req.session.clone().filter(|s| !s.is_empty()) else {
            return run_ephemeral(client, req);
        };
        if session_name.contains('\0') {
            return Err(Error::new(
                code::BAD_REQUEST,
                "Session name cannot contain NUL bytes.",
            ));
        }

        struct RunActiveGuard {
            active_runs: Arc<AtomicUsize>,
            last_used_ms: Arc<AtomicU64>,
        }
        impl Drop for RunActiveGuard {
            fn drop(&mut self) {
                self.last_used_ms.store(monotonic_ms(), Ordering::Release);
                self.active_runs.fetch_sub(1, Ordering::AcqRel);
            }
        }

        let mut attempt = 0u8;
        loop {
            let (reply_tx, reply_rx) = mpsc::channel();
            let started = Arc::new(AtomicBool::new(false));
            let cmd = SessionCommand::Run {
                client: client.clone(),
                req: req.clone(),
                reply: reply_tx,
                started: started.clone(),
            };

            let mut to_join: Vec<JoinHandle<()>> = Vec::new();
            let (active_runs, last_used_ms, sent_exited, sent_idle_expired) = {
                let mut map = self.lock_sessions();

                // Drain any session threads that already exited or expired on idle TTL.
                let exited_keys: Vec<String> = map
                    .iter()
                    .filter(|(_, h)| {
                        h.exited.load(Ordering::Acquire) || h.idle_expired.load(Ordering::Acquire)
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for key in exited_keys {
                    if let Some(mut dead) = map.remove(&key) {
                        if let Some(jh) = dead.handle.take() {
                            to_join.push(jh);
                        }
                    }
                }

                let pending_cmd = if let Some(handle) = map.get(&session_name) {
                    match handle.tx.send(cmd) {
                        Ok(()) => None,
                        Err(mpsc::SendError(returned_cmd)) => {
                            if let Some(mut dead) = map.remove(&session_name) {
                                if let Some(jh) = dead.handle.take() {
                                    to_join.push(jh);
                                }
                            }
                            Some(returned_cmd)
                        }
                    }
                } else {
                    Some(cmd)
                };

                if let Some(cmd) = pending_cmd {
                    while map.len() >= self.max_sessions {
                        let lru_key = map
                            .iter()
                            .filter(|(_, h)| h.active_runs.load(Ordering::Acquire) == 0)
                            .min_by_key(|(_, h)| h.last_used_ms.load(Ordering::Acquire))
                            .map(|(k, _)| k.clone());
                        let Some(evict_key) = lru_key else {
                            break;
                        };
                        if let Some(mut evicted) = map.remove(&evict_key) {
                            evicted.cancelled.store(true, Ordering::Release);
                            let _ = evicted.tx.send(SessionCommand::Close);
                            if let Some(jh) = evicted.handle.take() {
                                to_join.push(jh);
                            }
                        }
                    }

                    let handle = spawn_session_thread(&session_name, self.idle_ttl)?;
                    handle.tx.send(cmd).map_err(|_| {
                        Error::new(code::FAILED, "Failed to dispatch to script session")
                    })?;
                    let active_runs = handle.active_runs.clone();
                    let last_used_ms = handle.last_used_ms.clone();
                    let exited = handle.exited.clone();
                    let idle_expired = handle.idle_expired.clone();
                    active_runs.fetch_add(1, Ordering::AcqRel);
                    last_used_ms.store(monotonic_ms(), Ordering::Release);
                    map.insert(session_name.clone(), handle);
                    (active_runs, last_used_ms, exited, idle_expired)
                } else {
                    let handle = map.get(&session_name).expect("session just matched");
                    let active_runs = handle.active_runs.clone();
                    let last_used_ms = handle.last_used_ms.clone();
                    let exited = handle.exited.clone();
                    let idle_expired = handle.idle_expired.clone();
                    active_runs.fetch_add(1, Ordering::AcqRel);
                    last_used_ms.store(monotonic_ms(), Ordering::Release);
                    (active_runs, last_used_ms, exited, idle_expired)
                }
            };

            for jh in to_join {
                let _ = jh.join();
            }

            let run_guard = RunActiveGuard {
                active_runs,
                last_used_ms,
            };

            match reply_rx.recv() {
                Ok(result) => return result,
                Err(_) => {
                    drop(run_guard);
                    let ext_cancelled = req
                        .cancel
                        .as_ref()
                        .is_some_and(|c| c.load(Ordering::SeqCst));
                    if attempt == 0
                        && !ext_cancelled
                        && !started.load(Ordering::Acquire)
                        && sent_idle_expired.load(Ordering::Acquire)
                    {
                        let expired_handle = {
                            let mut map = self.lock_sessions();
                            let same = map
                                .get(&session_name)
                                .is_some_and(|h| Arc::ptr_eq(&h.exited, &sent_exited));
                            if same {
                                map.remove(&session_name).and_then(|mut h| h.handle.take())
                            } else {
                                None
                            }
                        };
                        if let Some(jh) = expired_handle {
                            let _ = jh.join();
                        }
                        attempt += 1;
                        continue;
                    }
                    return Err(Error::new(
                        code::FAILED,
                        format!("Script session {session_name:?} closed while running."),
                    ));
                }
            }
        }
    }

    /// Closes all active persistent sessions and joins their threads.
    pub fn close_all(&self) {
        let handles: Vec<SessionHandle> = {
            let mut map = self.lock_sessions();
            map.drain().map(|(_, h)| h).collect()
        };
        for mut h in handles {
            h.cancelled.store(true, Ordering::Release);
            let _ = h.tx.send(SessionCommand::Close);
            if let Some(jh) = h.handle.take() {
                let _ = jh.join();
            }
        }
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, SessionHandle>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

fn run_ephemeral(client: Arc<Client>, req: ScriptRequest) -> Result<ScriptOutput, Error> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut engine = JsEngine::new(cancelled)?;
    engine.execute(client, &req)
}

fn spawn_session_thread(name: &str, idle_ttl: Duration) -> Result<SessionHandle, Error> {
    let (tx, rx) = mpsc::channel::<SessionCommand>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let idle_expired = Arc::new(AtomicBool::new(false));
    let exited = Arc::new(AtomicBool::new(false));
    let last_used_ms = Arc::new(AtomicU64::new(monotonic_ms()));
    let active_runs = Arc::new(AtomicUsize::new(0));
    let thread_cancelled = cancelled.clone();
    let thread_idle_expired = idle_expired.clone();
    let thread_exited = exited.clone();
    let safe_name: String = name.chars().filter(|&c| c != '\0').take(32).collect();
    let thread_name = format!("orbit-js-{safe_name}");

    let handle = thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            session_thread_main(
                rx,
                thread_cancelled,
                thread_idle_expired,
                thread_exited,
                idle_ttl,
            )
        })
        .map_err(|e| Error::new(code::FAILED, format!("Failed to spawn session thread: {e}")))?;

    Ok(SessionHandle {
        tx,
        cancelled,
        last_used_ms,
        active_runs,
        idle_expired,
        exited,
        handle: Some(handle),
    })
}

fn session_thread_main(
    rx: mpsc::Receiver<SessionCommand>,
    cancelled: Arc<AtomicBool>,
    idle_expired: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    idle_ttl: Duration,
) {
    struct ExitGuard(Arc<AtomicBool>);
    impl Drop for ExitGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let _exit_guard = ExitGuard(exited);

    let mut engine: Option<JsEngine> = None;

    loop {
        match rx.recv_timeout(idle_ttl) {
            Ok(SessionCommand::Run {
                client,
                req,
                reply,
                started,
            }) => {
                started.store(true, Ordering::Release);
                if req.reset || engine.is_none() {
                    engine = None;
                    match JsEngine::new(cancelled.clone()) {
                        Ok(fresh) => engine = Some(fresh),
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            continue;
                        }
                    }
                }
                let result = if let Some(eng) = engine.as_mut() {
                    eng.execute(client, &req)
                } else {
                    Err(Error::new(code::FAILED, "Script engine unavailable."))
                };
                if engine.as_ref().is_some_and(|e| e.tainted) {
                    // Drop the tainted engine immediately; the next run will rebuild it lazily.
                    engine = None;
                }
                let _ = reply.send(result);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                idle_expired.store(true, Ordering::Release);
                drop(engine);
                break;
            }
            Ok(SessionCommand::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                drop(engine);
                break;
            }
        }
    }
}

struct JsEngine {
    ctx: Context,
    _rt: Runtime,
    state: Arc<Mutex<RunState>>,
    completion_rx: mpsc::Receiver<Completion>,
    base_instant: Instant,
    deadline_ms: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    tainted: bool,
}

impl Drop for JsEngine {
    fn drop(&mut self) {
        self.deadline_ms.store(0, Ordering::Release);
        self.interrupted.store(false, Ordering::Release);
        self._rt.set_interrupt_handler(None);
        self._rt.set_host_promise_rejection_tracker(None);
        clear_pending_promises(&self.ctx);
        let (client_opt, remaining_calls) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.timers.clear();
            st.unhandled_rejections.clear();
            let client_opt = st.client.take();
            let remaining_calls: Vec<InFlightCall> =
                st.in_flight_calls.drain().map(|(_, c)| c).collect();
            (client_opt, remaining_calls)
        };
        if let Some(client) = client_opt {
            for call in remaining_calls {
                client.cancel_pending(call.req_id);
            }
        }
    }
}

impl JsEngine {
    fn new(cancelled: Arc<AtomicBool>) -> Result<Self, Error> {
        let rt = Runtime::new()
            .map_err(|e| Error::new(code::FAILED, format!("QuickJS Runtime::new failed: {e}")))?;
        rt.set_memory_limit(MEMORY_LIMIT_BYTES);
        rt.set_max_stack_size(MAX_STACK_SIZE_BYTES);

        let base_instant = Instant::now();
        let deadline_ms = Arc::new(AtomicU64::new(0));
        let interrupted = Arc::new(AtomicBool::new(false));

        let ctx = Context::full(&rt)
            .map_err(|e| Error::new(code::FAILED, format!("QuickJS Context::full failed: {e}")))?;

        let (completion_tx, completion_rx) = mpsc::channel();
        let now = Instant::now();
        let state = Arc::new(Mutex::new(RunState {
            run_gen: 0,
            script_file: String::new(),
            calls: Vec::new(),
            in_flight_calls: HashMap::new(),
            client: None,
            deadline: now,
            max_deadline: now,
            allow_human_wait_extend: false,
            base_instant,
            deadline_ms: deadline_ms.clone(),
            cancel: None,
            completion_tx,
            timers: Vec::new(),
            logs: Vec::new(),
            unhandled_rejections: Vec::new(),
        }));

        {
            let state = state.clone();
            rt.set_host_promise_rejection_tracker(Some(Box::new(
                move |_ctx, promise, reason, is_handled| {
                    let key = js_value_identity(&promise);
                    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                    if is_handled {
                        if let Some(pos) =
                            st.unhandled_rejections.iter().rposition(|(k, _)| *k == key)
                        {
                            st.unhandled_rejections.remove(pos);
                        }
                    } else {
                        let exc = format_js_exception(reason);
                        st.unhandled_rejections.push((key, exc));
                    }
                },
            )));
        }

        register_host_bindings(&ctx, &state)?;
        eval_sdk(&ctx)?;

        let engine = Self {
            ctx,
            _rt: rt,
            state,
            completion_rx,
            base_instant,
            deadline_ms,
            cancelled,
            interrupted,
            tainted: false,
        };
        engine.set_interrupt_handler(None);
        Ok(engine)
    }

    fn set_interrupt_handler(&self, external_cancel: Option<Arc<AtomicBool>>) {
        let dl = self.deadline_ms.clone();
        let cancel = self.cancelled.clone();
        let interrupted = self.interrupted.clone();
        let base_instant = self.base_instant;
        self._rt.set_interrupt_handler(Some(Box::new(move || {
            let should_stop = cancel.load(Ordering::Acquire)
                || external_cancel
                    .as_ref()
                    .is_some_and(|ext| ext.load(Ordering::SeqCst))
                || {
                    let limit = dl.load(Ordering::Acquire);
                    limit != 0 && (base_instant.elapsed().as_millis() as u64) >= limit
                };
            if should_stop {
                interrupted.store(true, Ordering::Release);
            }
            should_stop
        })));
    }

    fn execute(&mut self, client: Arc<Client>, req: &ScriptRequest) -> Result<ScriptOutput, Error> {
        if req.code.contains('\0') {
            return Err(Error::new(
                code::BAD_REQUEST,
                "Script code cannot contain NUL bytes.",
            ));
        }
        if req
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::SeqCst))
        {
            return Err(Error::new(code::REFUSED, "Cancelled."));
        }
        let start = Instant::now();
        let timeout_ms = if req.timeout_ms == 0 {
            DEFAULT_TIMEOUT_MS
        } else {
            req.timeout_ms.min(MAX_TIMEOUT_MS)
        };
        let deadline = start + Duration::from_millis(timeout_ms);
        let max_deadline = start + Duration::from_millis(MAX_TIMEOUT_MS);
        let allow_human_wait_extend = req.timeout_ms == 0 || req.timeout_ms == DEFAULT_TIMEOUT_MS;

        // Drain any stale completions left over from an earlier run.
        while self.completion_rx.try_recv().is_ok() {}

        let (current_gen, script_file) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.run_gen = st.run_gen.wrapping_add(1);
            st.script_file = located::script_file_for_gen(st.run_gen);
            st.calls.clear();
            st.in_flight_calls.clear();
            st.client = Some(client);
            st.deadline = deadline;
            st.max_deadline = max_deadline;
            st.allow_human_wait_extend = allow_human_wait_extend;
            st.cancel = req.cancel.clone();
            st.timers.clear();
            st.logs.clear();
            st.unhandled_rejections.clear();
            (st.run_gen, st.script_file.clone())
        };

        let now_ms = self.base_instant.elapsed().as_millis() as u64;
        self.interrupted.store(false, Ordering::Release);
        self.deadline_ms
            .store(now_ms.saturating_add(timeout_ms).max(1), Ordering::Release);
        self.set_interrupt_handler(req.cancel.clone());

        let body = transform::transform_script(&req.code);
        let wrapped = wrap_script(&body);

        let run_result = self.run_loop(&wrapped, &script_file, current_gen, req.cancel.as_deref());

        // Always disarm the interrupt deadline, cancel any remaining in-flight
        // calls, clear orphaned JS pending promises, and detach client/timers.
        self.deadline_ms.store(0, Ordering::Release);
        self.interrupted.store(false, Ordering::Release);
        self.set_interrupt_handler(None);
        let (client_opt, remaining_calls, logs, calls, effective_timeout_ms) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let client_opt = st.client.take();
            st.cancel = None;
            st.timers.clear();
            st.unhandled_rejections.clear();
            let remaining_calls: Vec<InFlightCall> =
                st.in_flight_calls.drain().map(|(_, c)| c).collect();
            let effective_timeout_ms =
                st.deadline.saturating_duration_since(start).as_millis() as u64;
            (
                client_opt,
                remaining_calls,
                std::mem::take(&mut st.logs),
                std::mem::take(&mut st.calls),
                effective_timeout_ms,
            )
        };
        if let Some(client) = client_opt {
            for call in remaining_calls {
                client.cancel_pending(call.req_id);
            }
        }
        clear_pending_promises(&self.ctx);

        let duration_ms = start.elapsed().as_millis() as u64;
        match run_result {
            Ok(mut value) => {
                let image = super::extract_inline_image(&mut value);
                let done = |method: &str| {
                    calls
                        .iter()
                        .any(|c| c.method == method && c.outcome == CallOutcome::Done)
                };
                Ok(ScriptOutput {
                    value: super::bound_return_value(value),
                    image,
                    logs,
                    duration_ms,
                    left_tabs_open: done("open") && !done("release"),
                })
            }
            Err(RunFailure::Timeout { trace }) => {
                self.tainted = true;
                Err(Error::new(
                    code::FAILED,
                    describe_failure(
                        &format!("Script timed out after {effective_timeout_ms} ms"),
                        true,
                        &body,
                        &req.code,
                        &trace,
                        &script_file,
                        &calls,
                    ),
                ))
            }
            Err(RunFailure::Cancelled) => {
                self.tainted = true;
                Err(Error::new(code::REFUSED, "Cancelled."))
            }
            Err(RunFailure::JsError { err, trace }) => Err(Error::new(
                &err.code,
                describe_failure(
                    &err.message,
                    false,
                    &body,
                    &req.code,
                    &trace,
                    &script_file,
                    &calls,
                ),
            )),
        }
    }

    fn current_deadline(&self) -> Instant {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .deadline
    }

    fn run_loop(
        &self,
        wrapped: &str,
        script_file: &str,
        current_gen: u64,
        ext_cancel: Option<&AtomicBool>,
    ) -> Result<Value, RunFailure> {
        let is_ext_cancelled = || ext_cancel.is_some_and(|c| c.load(Ordering::SeqCst));

        // Initial evaluation of the async IIFE wrapper.
        let eval_res = self.ctx.with(|ctx| -> Result<(), RunFailure> {
            let mut options = EvalOptions::default();
            options.filename = Some(script_file.to_string());
            match ctx.eval_with_options::<(), _>(wrapped, options) {
                Ok(()) => Ok(()),
                Err(_) => Err(self.classify(
                    extract_caught_error(&ctx),
                    self.current_deadline(),
                    ext_cancel,
                )),
            }
        });
        eval_res?;

        loop {
            // 1. Drain all pending QuickJS jobs.
            let drain_res = self.ctx.with(|ctx| -> Result<(), RunFailure> {
                match ctx.drain_jobs() {
                    Ok(()) => Ok(()),
                    Err(job_err) => Err(self.classify(
                        extract_job_error(&ctx, job_err),
                        self.current_deadline(),
                        ext_cancel,
                    )),
                }
            });
            drain_res?;

            // 2. Check whether the async IIFE has settled.
            if let Some(settled) = check_run_done(&self.ctx)? {
                let unhandled: Vec<JsException> = {
                    let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                    st.unhandled_rejections
                        .drain(..)
                        .map(|(_, exc)| exc)
                        .collect()
                };
                return match settled {
                    Ok(val) => {
                        let mut iter = unhandled.into_iter();
                        if let Some(first) = iter.next() {
                            let rest: Vec<JsException> = iter.collect();
                            if !rest.is_empty() {
                                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                                for extra in rest {
                                    st.logs.push(format!(
                                        "[error] Unhandled promise rejection: {}",
                                        extra.message
                                    ));
                                }
                            }
                            Err(RunFailure::JsError {
                                err: Error::new(
                                    code::FAILED,
                                    format!("Unhandled promise rejection: {}", first.message),
                                ),
                                trace: first.stack,
                            })
                        } else {
                            Ok(val)
                        }
                    }
                    Err(err) => Err(err),
                };
            }

            // 3. Check cancellation and deadline.
            if is_ext_cancelled() {
                return Err(RunFailure::Cancelled);
            }
            let now = Instant::now();
            let deadline = self.current_deadline();
            if now >= deadline || self.cancelled.load(Ordering::Acquire) {
                return Err(RunFailure::Timeout {
                    trace: String::new(),
                });
            }

            // 4. Fire any expired sleep timers.
            let expired = take_expired_timers(&self.state, now);
            if !expired.is_empty() {
                for id in expired {
                    self.call_orbit_resolve(id, "null", ext_cancel)?;
                }
                continue;
            }

            // 4b. Timeout any expired in-flight Orbit calls.
            let expired_calls = take_expired_calls(&self.state, now);
            if !expired_calls.is_empty() {
                let client = self
                    .state
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .client
                    .clone();
                for (id, call) in expired_calls {
                    if let Some(ref client) = client {
                        client.cancel_pending(call.req_id);
                    }
                    self.record_outcome(id, CallOutcome::Failed);
                    let msg = format!(
                        "Orbit didn't answer {} within {} s.",
                        call.method, call.timeout_secs
                    );
                    self.call_orbit_reject(id, code::FAILED, &msg, ext_cancel)?;
                }
                continue;
            }

            // 5. Sleep on completion channel until next timer, call deadline, or run deadline.
            let deadline = self.current_deadline();
            let next_wake = [
                Some(deadline),
                next_timer_instant(&self.state),
                next_call_deadline(&self.state),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(deadline);
            let mut wait_dur = next_wake.saturating_duration_since(Instant::now());
            if ext_cancel.is_some() {
                wait_dur = wait_dur.min(Duration::from_millis(25));
            }

            match self.completion_rx.recv_timeout(wait_dur) {
                Ok(Completion::Call {
                    run_gen: msg_gen,
                    id,
                    outcome,
                }) => {
                    if msg_gen != current_gen {
                        // Stale reply from a previous timed-out run; ignore.
                        continue;
                    }
                    let still_pending = {
                        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                        st.in_flight_calls.remove(&id);
                        st.calls
                            .iter()
                            .rev()
                            .find(|c| c.id == id)
                            .is_some_and(|c| c.outcome == CallOutcome::Pending)
                    };
                    if !still_pending {
                        // Already timed out or settled; ignore late reply.
                        continue;
                    }
                    self.record_outcome(
                        id,
                        if outcome.is_ok() {
                            CallOutcome::Done
                        } else {
                            CallOutcome::Failed
                        },
                    );
                    match outcome {
                        Ok(val) => {
                            let json_str =
                                serde_json::to_string(&val).unwrap_or_else(|_| "null".into());
                            self.call_orbit_resolve(id, &json_str, ext_cancel)?;
                        }
                        Err(err) => {
                            self.call_orbit_reject(id, &err.code, &err.message, ext_cancel)?;
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Loop back to fire expired timers or check cancellation/deadline.
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(RunFailure::failed(
                        "Script completion channel closed unexpectedly.",
                    ));
                }
            }
        }
    }

    /// What an exception the engine threw means: a cancel, a timeout (the
    /// interrupt handler fired), or the script's own error.
    fn classify(
        &self,
        exc: JsException,
        deadline: Instant,
        ext_cancel: Option<&AtomicBool>,
    ) -> RunFailure {
        if ext_cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            RunFailure::Cancelled
        } else if self.interrupted.load(Ordering::Acquire)
            || Instant::now() >= deadline
            || self.cancelled.load(Ordering::Acquire)
        {
            RunFailure::Timeout { trace: exc.stack }
        } else {
            RunFailure::JsError {
                err: Error::new(code::FAILED, exc.message),
                trace: exc.stack,
            }
        }
    }

    fn call_orbit_resolve(
        &self,
        id: u64,
        json_str: &str,
        ext_cancel: Option<&AtomicBool>,
    ) -> Result<(), RunFailure> {
        self.ctx.with(|ctx| {
            let func: Function = ctx
                .globals()
                .get("__orbit_resolve")
                .map_err(|e| RunFailure::failed(format!("Missing __orbit_resolve: {e}")))?;
            match func.call::<_, ()>((id, json_str)) {
                Ok(()) => Ok(()),
                Err(_) => Err(self.classify(
                    extract_caught_error(&ctx),
                    self.current_deadline(),
                    ext_cancel,
                )),
            }
        })
    }

    fn call_orbit_reject(
        &self,
        id: u64,
        err_code: &str,
        message: &str,
        ext_cancel: Option<&AtomicBool>,
    ) -> Result<(), RunFailure> {
        self.ctx.with(|ctx| {
            let func: Function = ctx
                .globals()
                .get("__orbit_reject")
                .map_err(|e| RunFailure::failed(format!("Missing __orbit_reject: {e}")))?;
            match func.call::<_, ()>((id, err_code, message)) {
                Ok(()) => Ok(()),
                Err(_) => Err(self.classify(
                    extract_caught_error(&ctx),
                    self.current_deadline(),
                    ext_cancel,
                )),
            }
        })
    }

    fn record_outcome(&self, id: u64, outcome: CallOutcome) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(call) = st.calls.iter_mut().rev().find(|c| c.id == id) {
            call.outcome = outcome;
        }
    }
}

fn register_host_bindings(ctx: &Context, state: &Arc<Mutex<RunState>>) -> Result<(), Error> {
    ctx.with(|ctx| -> rquickjs::Result<()> {
        let globals = ctx.globals();

        // __orbit_start(id: u64, method: String, params_json: String, site: String)
        {
            let state = state.clone();
            let func = Function::new(
                ctx.clone(),
                move |id: u64, method: String, params_json: String, site: String| {
                    let (client, run_gen, deadline, cancel, tx) = {
                        let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                        let line = located::first_script_frame_in(&site, &st.script_file)
                            .and_then(|(line, _)| line.checked_sub(wrap_header_lines()))
                            .filter(|&line| line >= 1);
                        st.calls.push(CallRecord {
                            id,
                            method: method.clone(),
                            line,
                            outcome: CallOutcome::Pending,
                            own: site == SDK_OWN_CALL,
                        });
                        (
                            st.client.clone(),
                            st.run_gen,
                            st.deadline,
                            st.cancel.clone(),
                            st.completion_tx.clone(),
                        )
                    };
                    let Some(client) = client else {
                        let _ = tx.send(Completion::Call {
                            run_gen,
                            id,
                            outcome: Err(Error::new(
                                code::FAILED,
                                "No active Orbit client for script call.",
                            )),
                        });
                        return;
                    };
                    let params: Value = match serde_json::from_str(&params_json) {
                        Ok(v) => v,
                        Err(e) => {
                            let _ = tx.send(Completion::Call {
                                run_gen,
                                id,
                                outcome: Err(Error::new(
                                    code::BAD_REQUEST,
                                    format!("Invalid params JSON for {method}: {e}"),
                                )),
                            });
                            return;
                        }
                    };
                    if cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
                        let _ = tx.send(Completion::Call {
                            run_gen,
                            id,
                            outcome: Err(Error::new(code::REFUSED, "Cancelled.")),
                        });
                        return;
                    }
                    let tool_meta = crate::tools::find(&method);
                    let deadline = if tool_meta.is_some_and(|t| t.asks_the_person) {
                        let wait_ms = params
                            .get("timeout_ms")
                            .and_then(Value::as_u64)
                            .unwrap_or(300_000)
                            .clamp(1_000, MAX_TIMEOUT_MS);
                        let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                        if st.allow_human_wait_extend {
                            let extended = (Instant::now()
                                + Duration::from_millis(wait_ms)
                                + Duration::from_secs(5))
                            .min(st.max_deadline);
                            if extended > st.deadline {
                                st.deadline = extended;
                                let dl_ms = extended
                                    .saturating_duration_since(st.base_instant)
                                    .as_millis() as u64;
                                st.deadline_ms.store(dl_ms.max(1), Ordering::Relaxed);
                            }
                        }
                        st.deadline
                    } else {
                        deadline
                    };
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let call_timeout = match tool_meta {
                        Some(tool) if tool.asks_the_person => Some(remaining),
                        Some(tool) => Some(
                            tool.timeout()
                                .map(|t| t.min(remaining))
                                .unwrap_or(remaining),
                        ),
                        None => Some(Duration::from_secs(120).min(remaining)),
                    };

                    let call_tx = tx.clone();
                    let method_for_call = method.clone();
                    match client.start_call(
                        &method,
                        params,
                        Box::new(move |outcome| {
                            let _ = call_tx.send(Completion::Call {
                                run_gen,
                                id,
                                outcome,
                            });
                        }),
                    ) {
                        Ok(req_id) => {
                            let call_deadline = call_timeout.map(|t| Instant::now() + t);
                            let timeout_secs = call_timeout.unwrap_or_default().as_secs();
                            let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                            if st.run_gen == run_gen {
                                st.in_flight_calls.insert(
                                    id,
                                    InFlightCall {
                                        req_id,
                                        deadline: call_deadline,
                                        method: method_for_call,
                                        timeout_secs,
                                    },
                                );
                            } else {
                                drop(st);
                                client.cancel_pending(req_id);
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Completion::Call {
                                run_gen,
                                id,
                                outcome: Err(err),
                            });
                        }
                    }
                },
            )?;
            globals.set("__orbit_start", func)?;
        }

        // __orbit_sleep(id: u64, ms: f64)
        {
            let state = state.clone();
            let func = Function::new(ctx.clone(), move |id: u64, ms: f64| {
                let clamped_ms = if ms.is_finite() && ms > 0.0 {
                    ms.min(MAX_TIMEOUT_MS as f64) as u64
                } else {
                    0
                };
                let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                let wake_at = Instant::now() + Duration::from_millis(clamped_ms);
                st.timers.push((wake_at, id));
            })?;
            globals.set("__orbit_sleep", func)?;
        }

        // __orbit_log(level: String, text: String)
        {
            let state = state.clone();
            let func = Function::new(ctx.clone(), move |level: String, text: String| {
                let line = match level.as_str() {
                    "warn" => format!("[warn] {text}"),
                    "error" => format!("[error] {text}"),
                    _ => text,
                };
                let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                st.logs.push(line);
            })?;
            globals.set("__orbit_log", func)?;
        }

        // __orbit_fs(op: String, args_json: String) -> String
        {
            let func = Function::new(ctx.clone(), |op: String, args_json: String| -> String {
                host::handle_fs(&op, &args_json)
            })?;
            globals.set("__orbit_fs", func)?;
        }

        // __orbit_env(key: String) -> Option<String>
        {
            let func = Function::new(ctx.clone(), |key: String| -> Option<String> {
                host::get_env(&key)
            })?;
            globals.set("__orbit_env", func)?;
        }

        // __orbit_cwd() -> String
        {
            let func = Function::new(ctx.clone(), || -> String { host::get_cwd() })?;
            globals.set("__orbit_cwd", func)?;
        }

        // __orbit_skill(op: String, args_json: String) -> String
        {
            let func = Function::new(ctx.clone(), |op: String, args_json: String| -> String {
                host::handle_skill(&op, &args_json)
            })?;
            globals.set("__orbit_skill", func)?;
        }

        // __orbit_deliver(args_json: String) -> String
        {
            let func = Function::new(ctx.clone(), |args_json: String| -> String {
                host::handle_deliver(&args_json)
            })?;
            globals.set("__orbit_deliver", func)?;
        }

        // __orbit_help(topic: String) -> String
        {
            let func = Function::new(ctx.clone(), |topic: String| -> String {
                host::handle_help(&topic)
            })?;
            globals.set("__orbit_help", func)?;
        }

        // __orbit_btoa(input: String) -> String
        {
            let func = Function::new(
                ctx.clone(),
                |ctx: Ctx<'_>, input: String| -> rquickjs::Result<String> {
                    let mut bytes = Vec::with_capacity(input.len());
                    for ch in input.chars() {
                        let cp = ch as u32;
                        if cp > 0xff {
                            return Err(Exception::throw_type(
                                &ctx,
                                "btoa: character out of Latin1 range",
                            ));
                        }
                        bytes.push(cp as u8);
                    }
                    Ok(base64::engine::general_purpose::STANDARD.encode(&bytes))
                },
            )?;
            globals.set("__orbit_btoa", func)?;
        }

        // __orbit_atob(input: String) -> String
        {
            let func = Function::new(
                ctx.clone(),
                |ctx: Ctx<'_>, input: String| -> rquickjs::Result<String> {
                    const ENGINE: GeneralPurpose = GeneralPurpose::new(
                        &B64_ALPHABET,
                        GeneralPurposeConfig::new()
                            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
                    );
                    let clean: String = input
                        .chars()
                        .filter(|c| !matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' '))
                        .collect();
                    if clean.len() % 4 == 1 {
                        return Err(Exception::throw_type(&ctx, "atob: invalid base64 length"));
                    }
                    let bytes = ENGINE
                        .decode(clean.as_bytes())
                        .map_err(|_| Exception::throw_type(&ctx, "atob: invalid base64"))?;
                    Ok(bytes.into_iter().map(char::from).collect())
                },
            )?;
            globals.set("__orbit_atob", func)?;
        }

        // __orbit_url_parse(input: String, base: Option<String>) -> String (JSON)
        {
            let func = Function::new(
                ctx.clone(),
                |ctx: Ctx<'_>, input: String, base: Option<String>| -> rquickjs::Result<String> {
                    let parsed = match base.as_deref() {
                        Some(b) => url::Url::parse(b).and_then(|u| u.join(&input)),
                        None => url::Url::parse(&input),
                    };
                    let u = parsed
                        .map_err(|e| Exception::throw_type(&ctx, &format!("Invalid URL: {e}")))?;
                    let host = match (u.host_str(), u.port()) {
                        (Some(h), Some(p)) => format!("{h}:{p}"),
                        (Some(h), None) => h.to_string(),
                        (None, _) => String::new(),
                    };
                    Ok(serde_json::json!({
                        "href": u.as_str(),
                        "origin": u.origin().ascii_serialization(),
                        "protocol": format!("{}:", u.scheme()),
                        "username": u.username(),
                        "password": u.password().unwrap_or(""),
                        "host": host,
                        "hostname": u.host_str().unwrap_or(""),
                        "port": u.port().map(|p| p.to_string()).unwrap_or_default(),
                        "pathname": u.path(),
                        "search": u.query().map(|q| format!("?{q}")).unwrap_or_default(),
                        "hash": u.fragment().map(|f| format!("#{f}")).unwrap_or_default(),
                    })
                    .to_string())
                },
            )?;
            globals.set("__orbit_url_parse", func)?;
        }

        // __orbit_qs_parse(query: String) -> String (JSON array of [k, v])
        {
            let func = Function::new(ctx.clone(), |query: String| -> String {
                let q = query.strip_prefix('?').unwrap_or(&query);
                let pairs: Vec<(String, String)> = url::form_urlencoded::parse(q.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                serde_json::to_string(&pairs).unwrap_or_else(|_| "[]".to_string())
            })?;
            globals.set("__orbit_qs_parse", func)?;
        }

        // __orbit_qs_stringify(entries_json: String) -> String
        {
            let func = Function::new(ctx.clone(), |entries_json: String| -> String {
                let pairs: Vec<(String, String)> =
                    serde_json::from_str(&entries_json).unwrap_or_default();
                let mut ser = url::form_urlencoded::Serializer::new(String::new());
                ser.extend_pairs(pairs);
                ser.finish()
            })?;
            globals.set("__orbit_qs_stringify", func)?;
        }

        Ok(())
    })
    .map_err(|e| {
        Error::new(
            code::FAILED,
            format!("Failed to register host bindings: {e}"),
        )
    })
}

fn eval_sdk(ctx: &Context) -> Result<(), Error> {
    ctx.with(|ctx| match ctx.eval::<(), _>(SDK_JS) {
        Ok(()) => Ok(()),
        Err(_) => {
            let msg = extract_caught_error(&ctx).message;
            Err(Error::new(
                code::FAILED,
                format!("Failed to initialize Orbit SDK: {msg}"),
            ))
        }
    })
}

/// What the wrapper puts before the user's (transformed) script.
const WRAP_HEAD: &str = "globalThis.__orbit_run_done = false;\n\
     globalThis.__orbit_run_value = undefined;\n\
     globalThis.__orbit_run_error = undefined;\n\
     (async () => {\n";

/// How many lines come before the user's first line in a wrapped script.
fn wrap_header_lines() -> usize {
    WRAP_HEAD.matches('\n').count()
}

fn wrap_script(body: &str) -> String {
    format!(
        "{WRAP_HEAD}{body}\n\
         }})().then(\n\
           (v) => {{\n\
             if (v === undefined) {{\n\
               globalThis.__orbit_run_value = \"null\";\n\
             }} else {{\n\
               try {{\n\
                 const __s = JSON.stringify(v);\n\
                 globalThis.__orbit_run_value = __s === undefined ? \"null\" : __s;\n\
               }} catch (_) {{\n\
                 globalThis.__orbit_run_value = JSON.stringify(String(v));\n\
               }}\n\
             }}\n\
             globalThis.__orbit_run_done = true;\n\
           }},\n\
           (e) => {{\n\
             globalThis.__orbit_run_error = globalThis.__orbit_serialize_error(e);\n\
             globalThis.__orbit_run_done = true;\n\
           }}\n\
         );"
    )
}

fn check_run_done(ctx: &Context) -> Result<Option<Result<Value, RunFailure>>, RunFailure> {
    ctx.with(|ctx| {
        let globals = ctx.globals();
        let done: bool = globals.get("__orbit_run_done").unwrap_or(false);
        if !done {
            return Ok(None);
        }
        let err_json: Option<String> = globals.get("__orbit_run_error").ok().flatten();
        if let Some(err_str) = err_json {
            return Ok(Some(Err(parse_serialized_js_error(&err_str))));
        }
        let val_json: Option<String> = globals.get("__orbit_run_value").ok().flatten();
        let value = match val_json {
            Some(s) => serde_json::from_str(&s).unwrap_or(Value::String(s)),
            None => Value::Null,
        };
        Ok(Some(Ok(value)))
    })
}

fn parse_serialized_js_error(raw: &str) -> RunFailure {
    let Ok(obj) = serde_json::from_str::<Value>(raw) else {
        return RunFailure::failed(raw);
    };
    let field = |name: &str| {
        obj.get(name)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let err_code = field("code").unwrap_or(code::FAILED);
    let message = field("message").unwrap_or(raw);
    // The error's own stack first; then, for a failed Orbit call, the stack
    // of the script line that made it.
    let trace = [field("stack"), field("site")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
    RunFailure::JsError {
        err: Error::new(err_code, message),
        trace,
    }
}

/// The error a failed run answers with: the message, the script line it
/// failed at, and the Orbit calls it made, all bounded in size.
///
/// A timeout's line is only "near": QuickJS marks a loop too tight to hold
/// any call at the start of its function rather than at the loop.
fn describe_failure(
    message: &str,
    timed_out: bool,
    body: &str,
    source: &str,
    trace: &str,
    script_file: &str,
    calls: &[CallRecord],
) -> String {
    let last_line_of = |outcome: CallOutcome| {
        calls
            .iter()
            .rev()
            .find(|c| c.outcome == outcome)
            .and_then(|c| c.line)
    };
    let place = located::place_in_source_for(script_file, trace, body, source, wrap_header_lines());
    let mut message_owned = message.trim_end().to_string();
    if let Some(p) = place {
        if message_owned == "not a function" {
            if let Some(line_text) = source.lines().nth(p.line - 1) {
                if let Some((callee, _)) = located::callee_at(line_text, p.column) {
                    message_owned = format!("{callee} is not a function");
                }
            }
        }
    }
    let mut out = clip(&message_owned, MAX_ERROR_MESSAGE_CHARS);
    let line = place
        .map(|p| p.line)
        .or_else(|| last_line_of(CallOutcome::Failed))
        .or_else(|| last_line_of(CallOutcome::Pending));
    if let Some((line, text)) = line.and_then(|n| Some((n, source.lines().nth(n - 1)?))) {
        out.push_str(&format!(
            "\n  {} script line {line}: {}",
            if timed_out { "near" } else { "at" },
            clip(text.trim(), MAX_SOURCE_LINE_CHARS)
        ));
    }
    let list = |outcome: CallOutcome| {
        let matching: Vec<&CallRecord> = calls
            .iter()
            .filter(|c| c.outcome == outcome && !c.own)
            .collect();
        let skipped = matching.len().saturating_sub(MAX_LISTED_CALLS);
        let mut names: Vec<String> = matching[skipped..]
            .iter()
            .map(|c| match c.line {
                Some(line) => format!("{} (line {line})", c.method),
                None => c.method.clone(),
            })
            .collect();
        if skipped > 0 {
            names.insert(0, format!("...{skipped} earlier"));
        }
        (matching.len(), names.join(", "))
    };
    let (done, done_names) = list(CallOutcome::Done);
    out.push_str(&format!(
        "\n  orbit calls completed before the failure: {done}"
    ));
    if done > 0 {
        out.push_str(&format!(" ({done_names})"));
    }
    for (outcome, label) in [
        (CallOutcome::Failed, "failed"),
        (CallOutcome::Pending, "still running"),
    ] {
        let (count, names) = list(outcome);
        if count > 0 {
            out.push_str(&format!("\n  orbit calls {label}: {names}"));
        }
    }
    out
}

/// `text` cut to at most `max` characters, marked when cut.
fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_string(),
    }
}

fn clear_pending_promises(ctx: &Context) {
    ctx.with(|ctx| {
        if let Ok(func) = ctx.globals().get::<_, Function>("__orbit_clear_pending") {
            let _ = func.call::<_, ()>(());
        }
    });
}

fn js_value_identity(val: &JsValue<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    val.hash(&mut hasher);
    hasher.finish()
}

fn take_expired_timers(state: &Arc<Mutex<RunState>>, now: Instant) -> Vec<u64> {
    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
    let mut expired = Vec::new();
    let mut i = 0;
    while i < st.timers.len() {
        if st.timers[i].0 <= now {
            expired.push(st.timers.swap_remove(i).1);
        } else {
            i += 1;
        }
    }
    expired
}

fn next_timer_instant(state: &Arc<Mutex<RunState>>) -> Option<Instant> {
    let st = state.lock().unwrap_or_else(|p| p.into_inner());
    st.timers.iter().map(|(at, _)| *at).min()
}

fn take_expired_calls(state: &Arc<Mutex<RunState>>, now: Instant) -> Vec<(u64, InFlightCall)> {
    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
    let expired_ids: Vec<u64> = st
        .in_flight_calls
        .iter()
        .filter_map(|(&id, call)| call.deadline.filter(|&dl| dl <= now).map(|_| id))
        .collect();
    expired_ids
        .into_iter()
        .filter_map(|id| st.in_flight_calls.remove(&id).map(|c| (id, c)))
        .collect()
}

fn next_call_deadline(state: &Arc<Mutex<RunState>>) -> Option<Instant> {
    let st = state.lock().unwrap_or_else(|p| p.into_inner());
    st.in_flight_calls.values().filter_map(|c| c.deadline).min()
}

fn extract_caught_error(ctx: &Ctx<'_>) -> JsException {
    let val = ctx.catch();
    format_js_exception(val)
}

fn extract_job_error(ctx: &Ctx<'_>, job_err: rquickjs::JobError) -> JsException {
    match job_err.into_value(ctx) {
        Ok(val) => format_js_exception(val),
        Err(e) => JsException {
            message: format!("Script job error: {e}"),
            stack: String::new(),
        },
    }
}

fn format_js_exception(val: JsValue<'_>) -> JsException {
    if let Some(exc) = val.as_exception() {
        let msg = exc.message().unwrap_or_default();
        let stack = exc.stack().unwrap_or_default();
        let message = if msg.is_empty() { stack.clone() } else { msg };
        if !message.is_empty() {
            return JsException { message, stack };
        }
    }
    let message = match val.as_string().and_then(|s| s.to_string().ok()) {
        Some(s) => s,
        None => format!("{val:?}"),
    };
    JsException {
        message,
        stack: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::{Reply, Request},
        socket::{tests::Folder, Listener},
    };
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};

    fn mock_orbit_server(listener: Listener) -> JoinHandle<()> {
        thread::spawn(move || {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            // The test page in t99 exposes a new version after every wait.
            let mut version = 0;
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let Ok(req) = Request::from_line(&line) else {
                    break;
                };
                let reply = match req.method.as_str() {
                    "hello" => Reply::ok(req.id, json!({ "protocol": 1, "orbit": "mock" })),
                    "echo" => Reply::ok(req.id, req.params),
                    "slow_echo" => {
                        let ms = req.params.get("ms").and_then(Value::as_u64).unwrap_or(20);
                        thread::sleep(Duration::from_millis(ms));
                        Reply::ok(req.id, req.params)
                    }
                    "fail_paused" => Reply::error(
                        req.id,
                        Error::new(code::PAUSED, "The person took the window over."),
                    ),
                    "fail_stopped" => Reply::error(
                        req.id,
                        Error::new(code::STOPPED, "The person closed the window."),
                    ),
                    "open" => Reply::ok(
                        req.id,
                        json!({
                            "tab": "t42",
                            "url": req.params.get("url").and_then(Value::as_str).unwrap_or(""),
                            "title": "Example Domain",
                            "text": "Opened t42",
                        }),
                    ),
                    "wait" if req.params["tab"] == "t99" => {
                        version += 1;
                        Reply::ok(
                            req.id,
                            json!({ "happened": req.params["value"] != "#missing" }),
                        )
                    }
                    "read" | "snapshot" | "eval" if req.params["tab"] == "t99" => Reply::ok(
                        req.id,
                        json!({ "value": version, "text": version.to_string() }),
                    ),
                    "snapshot" => Reply::ok(
                        req.id,
                        json!({
                            "text": "button \"Sign in\" [ref=e1]\nlink \"Docs\" [ref=e2]",
                        }),
                    ),
                    "navigate" => Reply::ok(
                        req.id,
                        json!({
                            "text": "Now at t42: Next Page\nhttps://example.com/next",
                            "tab": "t42",
                            "url": "https://example.com/next",
                            "loaded": true,
                        }),
                    ),
                    "read" => Reply::ok(
                        req.id,
                        json!({ "text": "Read Page\nhttps://example.com/read\n\nBody text" }),
                    ),
                    "tabs" => Reply::ok(
                        req.id,
                        json!({
                            "tabs": [
                                { "tab": "t7", "url": "https://other.example/", "title": "Other", "showing": false },
                                { "tab": "t42", "url": "https://example.com/landed", "title": "Landed", "showing": true },
                            ],
                        }),
                    ),
                    "click" => Reply::ok(
                        req.id,
                        json!({
                            "clicked": req.params,
                            "text": "Clicked",
                            "receipt": { "action": "click", "ok": true },
                        }),
                    ),
                    "upload" | "downloads" | "wait_for_download" | "mouse" | "drag_and_drop"
                    | "press" | "space" | "split" | "pins" | "history" | "extensions" => Reply::ok(
                        req.id,
                        json!({
                            "method": req.method,
                            "params": req.params,
                        }),
                    ),
                    "screenshot" => Reply::ok(
                        req.id,
                        json!({
                            "image": {
                                "data": "A".repeat(45_000),
                                "mime": "image/png",
                            }
                        }),
                    ),
                    "wait_for_control" => {
                        if let Some(delay_ms) = req.params.get("delay_ms").and_then(Value::as_u64) {
                            thread::sleep(Duration::from_millis(delay_ms));
                        }
                        Reply::ok(
                            req.id,
                            json!({
                                "method": req.method,
                                "params": req.params,
                            }),
                        )
                    }
                    "wait" | "type" | "select" | "hover" | "cdp" | "cookies" | "pdf"
                    | "set_audio_muted" | "network" | "task" | "release" | "hand_off"
                    | "take_over" | "close_tab" => Reply::ok(
                        req.id,
                        json!({
                            "method": req.method,
                            "params": req.params,
                            "receipt": { "method": req.method },
                        }),
                    ),
                    other => Reply::error(
                        req.id,
                        Error::new(code::UNKNOWN_METHOD, format!("unknown {other}")),
                    ),
                };
                if writer
                    .write_all((reply.to_line() + "\n").as_bytes())
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    fn connect_mock(label: &str) -> (Folder, Arc<Client>, JoinHandle<()>) {
        let folder = Folder::new(label);
        let path = folder.0.join("agent.sock");
        let server = mock_orbit_server(Listener::bind(&path).unwrap());
        let client = Arc::new(Client::connect(&path, "script-test", "1").unwrap());
        (folder, client, server)
    }

    #[test]
    fn infinite_loop_times_out_and_recovers_on_next_run() {
        let (_folder, client, server) = connect_mock("timeout");
        let mgr = SessionManager::new();

        let t0 = Instant::now();
        let err = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "while (true) {}".into(),
                    session: Some("t-session".into()),
                    reset: false,
                    timeout_ms: 200,
                    cancel: None,
                },
            )
            .unwrap_err();
        let elapsed = t0.elapsed();
        assert!(
            err.message.contains("timed out"),
            "expected timeout error, got: {err}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "timeout took too long: {elapsed:?}"
        );

        // The very next run in the same session must succeed.
        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "1 + 2".into(),
                    session: Some("t-session".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value, json!(3));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn promise_all_concurrent_calls() {
        let (_folder, client, server) = connect_mock("promise-all");
        let mgr = SessionManager::new();

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: r#"
                        const results = await Promise.all([
                            orbit.call("echo", { n: 1 }),
                            orbit.call("echo", { n: 2 }),
                            orbit.call("echo", { n: 3 }),
                            orbit.call("echo", { n: 4 }),
                        ]);
                        results.map(r => r.n)
                    "#
                    .into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value, json!([1, 2, 3, 4]));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn parallel_reads_share_one_wait_across_handles_in_either_order() {
        let (_folder, client, server) = connect_mock("read-order");
        let mgr = SessionManager::new();
        let out = run_once(
            &mgr,
            &client,
            r##"
                const a = orbit.page("t99"), b = orbit.page(a.id);
                await a.click("e1");
                const first = await Promise.all([a.read(), b.snapshot(), a.eval("version")]);
                await b.locator("#more").click();
                const second = await Promise.all([a.eval("version"), b.snapshot(), b.read()]);
                return [first, second, await a.read()];
            "##,
            5_000,
        )
        .unwrap();
        assert_eq!(out.value, json!([["1", "1", 1], [2, "2", "2"], "2"]));
        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn the_first_session_name_shares_the_default_session() {
        let mgr = SessionManager::new();
        let d = "__default__";
        assert_eq!(mgr.connection_session(None, d), d);
        assert_eq!(mgr.connection_session(Some("s".into()), d), d);
        assert_eq!(mgr.connection_session(None, d), d);
        assert_eq!(mgr.connection_session(Some("s".into()), d), d);
        assert_eq!(mgr.connection_session(Some("other".into()), d), "other");
        assert_eq!(mgr.connection_session(Some(d.into()), d), d);
    }

    #[test]
    fn a_submit_that_asks_to_confirm_is_answered_or_reported() {
        let (_folder, client, server) = connect_mock("fill-dialog");
        let mgr = SessionManager::new();
        let out = run_once(
            &mgr,
            &client,
            r##"
                // A fake browser: the submit click opens a confirm, which
                // blocks every read until it is answered.
                const calls = [];
                let open = false;
                globalThis.__orbit_start = (id, method, params) => {
                    const a = JSON.parse(params);
                    calls.push(method === "batch" ? "batch:" + a.steps.map(s => s.tool).join(",") : method);
                    const reply = (v) => Promise.resolve().then(() => __orbit_resolve(id, JSON.stringify(v)));
                    const blocked = () => Promise.resolve().then(() => __orbit_reject(id, "refused", "A confirm dialog is open"));
                    if (method === "eval") {
                        if (open) return blocked();
                        const src = String(a.expression || a.code || a.fn || "");
                        if (src.includes("token")) return reply({ value: { fields: { "Your name": { kind: "text", locator: "css=#name" } }, submit: "css=#book" } });
                        return reply({ value: { errors: [], status: ["Booked."] } });
                    }
                    if (method === "batch") {
                        open = true;
                        return reply({ text: "", steps: a.steps.map((s, i) => ({ tool: s.tool, ok: true,
                            result: i === a.steps.length - 1 ? { receipt: { dialog: { type: "confirm", message: "Book at 14:30?" } } } : {} })) });
                    }
                    if (method === "dialog") { open = false; return reply({ text: "Accepted." }); }
                    if (method === "wait") return open ? blocked() : reply({ happened: true });
                    return reply({});
                };
                const p = orbit.page("t5");
                const left = await p.fill({ "Your name": "Sam" }, { submit: "Book" });
                const leftCalls = calls.splice(0);
                await p.dialog(true);
                await p.read();
                const afterAnswer = calls.splice(0);
                const answered = await p.fill({ "Your name": "Sam" }, { submit: "Book", dialog: "accept" });
                return {
                    left: [left.submitted, left.dialog, left.status ?? null, /p\.dialog\(true\)/.test(left.text), leftCalls.includes("wait")],
                    answered: [answered.submitted, answered.dialog, answered.status, /was accepted/.test(answered.text)],
                    afterAnswer,
                };
            "##,
            5_000,
        )
        .unwrap();
        assert_eq!(
            out.value,
            json!({
                "left": [true, { "type": "confirm", "message": "Book at 14:30?", "answered": false }, null, true, false],
                "answered": [true, { "type": "confirm", "message": "Book at 14:30?", "answered": true, "accepted": true }, ["Booked."], true],
                // The read after an answer waits for what the answer let go on.
                "afterAnswer": ["dialog", "wait", "read"],
            })
        );
        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn an_older_wait_cannot_consume_a_new_click_or_block_another_tab() {
        let (_folder, client, server) = connect_mock("wait-race");
        let mgr = SessionManager::new();
        let out = run_once(
            &mgr,
            &client,
            r#"
                const a = orbit.page("t99"), b = orbit.page(a.id);
                await a.click("e1");
                const start = __orbit_start;
                const held = new Promise(resolve => {
                    globalThis.__orbit_start = (id, method, params, site) => {
                        if (method === "wait") resolve(() => start(id, method, params, site));
                        else start(id, method, params, site);
                    };
                });
                const first = a.read();
                const resume = await held;
                globalThis.__orbit_start = start;
                await orbit.page("t7").snapshot();
                await b.click("e2");
                resume();
                return [await first, await a.read(), await b.read()];
            "#,
            5_000,
        )
        .unwrap();
        assert_eq!(out.value, json!(["1", "2", "2"]));
        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn explicit_waits_opt_outs_and_document_changes_avoid_extra_waits() {
        let (_folder, client, server) = connect_mock("wait-clear");
        let mgr = SessionManager::new();
        let out = run_once(
            &mgr,
            &client,
            r##"
                const a = orbit.page("t99"), b = orbit.page(a.id);
                await a.click("e1");
                const ready = await b.waitForSelector("#ready");
                const result = [ready.happened, await a.read()];
                await a.click("e1");
                const timeout = await b.waitForSelector("#missing");
                result.push(timeout.happened, await a.read());
                await a.click("e1", {settle: false});
                await b.locator("#more").click({mode: "fast"});
                result.push(await a.read(), await b.read());
                for (const clear of [() => b.goto("about:blank"), () => b.close(), () => orbit.release()]) {
                    await a.click("e1");
                    await clear();
                    result.push(await a.read());
                }
                return result;
            "##,
            5_000,
        )
        .unwrap();
        assert_eq!(
            out.value,
            json!([true, "1", false, "2", "2", "2", "2", "2", "2"])
        );
        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn named_session_keeps_clicks_but_restarts_abandoned_waits() {
        let (_folder, client, server) = connect_mock("wait-session");
        let mgr = SessionManager::new();
        let run = |code: &str| {
            mgr.run(
                client.clone(),
                ScriptRequest {
                    code: code.into(),
                    session: Some("wait-session".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
        };
        run("const p = orbit.page('t99'); await p.click('e1');").unwrap();
        let read = "return await orbit.page('t99').read();";
        assert_eq!(run(read).unwrap().value, "1");
        let err =
            run("await p.click('e1'); void p.read(); throw new Error('abandoned');").unwrap_err();
        assert!(err.message.contains("abandoned"), "{err}");
        assert_eq!(run(read).unwrap().value, "2");
        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn session_persists_variables_and_resets() {
        let (_folder, client, server) = connect_mock("persist");
        let mgr = SessionManager::new();

        let out1 = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "const count = 41; count".into(),
                    session: Some("p-session".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out1.value, json!(41));

        let out2 = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "count + 1".into(),
                    session: Some("p-session".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out2.value, json!(42));

        let out3 = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "typeof count".into(),
                    session: Some("p-session".into()),
                    reset: true,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out3.value, json!("undefined"));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn propagates_paused_and_stopped_error_codes() {
        let (_folder, client, server) = connect_mock("err-codes");
        let mgr = SessionManager::new();

        let err_paused = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: r#"await orbit.call("fail_paused", {})"#.into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap_err();
        assert_eq!(err_paused.code, code::PAUSED);

        let err_stopped = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: r#"await orbit.call("fail_stopped", {})"#.into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap_err();
        assert_eq!(err_stopped.code, code::STOPPED);

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn script_errors_say_where_they_happened() {
        let (_folder, client, server) = connect_mock("err-where");
        let mgr = SessionManager::new();
        let run = |code: &str| {
            mgr.run(
                client.clone(),
                ScriptRequest {
                    code: code.into(),
                    session: Some("err-where".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap_err()
        };

        let err = run("undefinedThing.foo()");
        assert_eq!(err.code, code::FAILED);
        assert!(
            err.message.starts_with("undefinedThing is not defined"),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains("at script line 1: undefinedThing.foo()"),
            "{}",
            err.message
        );

        let err = run("const n = 1;\nawait orbit.eval(n)");
        assert!(
            err.message.starts_with("orbit.eval is not a function"),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains("at script line 2: await orbit.eval(n)"),
            "{}",
            err.message
        );

        let err = run("const x =\n  2;\nfunction f() {\n  return missing.y;\n}\nf()");
        assert!(
            err.message.starts_with("missing is not defined"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("at script line 4: return missing.y;"),
            "{}",
            err.message
        );

        let err = run("let ok = 1;\nfoo(;");
        assert!(
            err.message.contains("at script line 2: foo(;"),
            "{}",
            err.message
        );

        let err = run("throw new Error('boom')");
        assert!(err.message.starts_with("boom"), "{}", err.message);
        assert!(
            err.message
                .contains("at script line 1: throw new Error('boom')"),
            "{}",
            err.message
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn sleep_and_console_logs_work() {
        let (_folder, client, server) = connect_mock("sleep-logs");
        let mgr = SessionManager::new();

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: r#"
                        console.log("hello", 123);
                        console.warn("careful");
                        console.error("boom");
                        await sleep(25);
                        "ok"
                    "#
                    .into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value, json!("ok"));
        assert_eq!(
            out.logs,
            vec!["hello 123", "[warn] careful", "[error] boom"]
        );
        assert!(out.duration_ms >= 20);

        let tool_val = out.to_tool_value();
        assert_eq!(tool_val["value"], json!("ok"));
        assert!(tool_val["text"]
            .as_str()
            .unwrap()
            .contains("[warn] careful"));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn sdk_open_page_find_ref_error_code_and_fs_json() {
        let (folder, client, server) = connect_mock("sdk-api");
        let mgr = SessionManager::new();
        let json_path = folder.0.join("state.json");
        let json_path_js = serde_json::to_string(&json_path.display().to_string()).unwrap();

        let code_str = format!(
            r#"
            const page = await orbit.open("https://example.com");
            const isPage = page instanceof Page;
            const snap = await page.snapshot();
            const ref1 = findRef(snap, "Sign in");
            const ref2 = page.findRef(snap, /docs/i);
            const clickRes = await page.click("@" + ref1);

            let caughtCode = null;
            let caughtIsOrbitError = false;
            try {{
                await orbit.call("fail_paused", {{}});
            }} catch (e) {{
                caughtIsOrbitError = e instanceof OrbitError;
                caughtCode = e.code;
            }}

            const p = {json_path_js};
            fs.writeJson(p, {{ tab: page.id, refs: [ref1, ref2] }});
            const roundtrip = fs.readJson(p);

            return {{
                isPage,
                tabId: page.id,
                ref1,
                ref2,
                clickedRef: clickRes.clicked.ref,
                caughtIsOrbitError,
                caughtCode,
                roundtrip,
            }};
            "#
        );

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: code_str,
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();

        assert_eq!(out.value["isPage"], json!(true));
        assert_eq!(out.value["tabId"], json!("t42"));
        assert_eq!(out.value["ref1"], json!("e1"));
        assert_eq!(out.value["ref2"], json!("e2"));
        assert_eq!(out.value["clickedRef"], json!("e1"));
        assert_eq!(out.value["caughtIsOrbitError"], json!(true));
        assert_eq!(out.value["caughtCode"], json!(code::PAUSED));
        assert_eq!(
            out.value["roundtrip"],
            json!({ "tab": "t42", "refs": ["e1", "e2"] })
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn sdk_phase_7a_methods_forward_expected_payloads() {
        let (_folder, client, server) = connect_mock("sdk-phase-7a");
        let mgr = SessionManager::new();

        let code = r#"
            const page = await orbit.open("https://example.com");
            const upByRef = await page.upload("@e5", "/tmp/a.txt", { then_snapshot: true });
            const upByRefArr = await page.setFiles("e6", ["/tmp/a.txt", "/tmp/b.txt"]);
            const upChooser = await page.upload(["/tmp/c.txt"], { then_snapshot: false });
            const dls = await orbit.downloads({ limit: 5, active_only: true });
            const waitDl = await page.waitForDownload({ save_as: "/tmp/out", timeout_ms: 5000, since_key: 2 });
            const mClick = await page.mouseClick(10, 20, { button: "right", double: true });
            const mMove = await page.mouseMove(30, 40);
            const mDown = await page.mouseDown(50, 60);
            const mUp = await page.mouseUp(50, 60);
            const mWheel = await page.mouseWheel(70, 80, 12, -120);
            const dndRefs = await page.dragAndDrop("@e1", "e2", { steps: 5 });
            const dndCoords = await page.dragAndDrop({ x: 1, y: 2 }, { x: 100, y: 200 });
            const kDown = await page.keyDown("Shift");
            const kUp = await page.keyUp("Shift", ["control"]);
            return {
                upByRef,
                upByRefArr,
                upChooser,
                dls,
                waitDl,
                mClick,
                mMove,
                mDown,
                mUp,
                mWheel,
                dndRefs,
                dndCoords,
                kDown,
                kUp,
            };
        "#;

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: code.into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();

        assert_eq!(
            out.value["upByRef"],
            json!({
                "method": "upload",
                "params": { "tab": "t42", "ref": "e5", "files": ["/tmp/a.txt"], "then_snapshot": true }
            })
        );
        assert_eq!(
            out.value["upByRefArr"],
            json!({
                "method": "upload",
                "params": { "tab": "t42", "ref": "e6", "files": ["/tmp/a.txt", "/tmp/b.txt"] }
            })
        );
        assert_eq!(
            out.value["upChooser"],
            json!({
                "method": "upload",
                "params": { "tab": "t42", "files": ["/tmp/c.txt"], "then_snapshot": false }
            })
        );
        assert_eq!(
            out.value["dls"],
            json!({
                "method": "downloads",
                "params": { "limit": 5, "active_only": true }
            })
        );
        assert_eq!(
            out.value["waitDl"],
            json!({
                "method": "wait_for_download",
                "params": { "tab": "t42", "save_as": "/tmp/out", "timeout_ms": 5000, "since_key": 2 }
            })
        );
        assert_eq!(
            out.value["mClick"],
            json!({
                "method": "mouse",
                "params": { "tab": "t42", "action": "click", "x": 10, "y": 20, "button": "right", "double": true }
            })
        );
        assert_eq!(
            out.value["mMove"],
            json!({
                "method": "mouse",
                "params": { "tab": "t42", "action": "move", "x": 30, "y": 40 }
            })
        );
        assert_eq!(
            out.value["mDown"],
            json!({
                "method": "mouse",
                "params": { "tab": "t42", "action": "down", "x": 50, "y": 60 }
            })
        );
        assert_eq!(
            out.value["mUp"],
            json!({
                "method": "mouse",
                "params": { "tab": "t42", "action": "up", "x": 50, "y": 60 }
            })
        );
        assert_eq!(
            out.value["mWheel"],
            json!({
                "method": "mouse",
                "params": { "tab": "t42", "action": "wheel", "x": 70, "y": 80, "delta_x": 12, "delta_y": -120 }
            })
        );
        assert_eq!(
            out.value["dndRefs"],
            json!({
                "method": "drag_and_drop",
                "params": { "tab": "t42", "source_ref": "e1", "target_ref": "e2", "steps": 5 }
            })
        );
        assert_eq!(
            out.value["dndCoords"],
            json!({
                "method": "drag_and_drop",
                "params": { "tab": "t42", "source_x": 1, "source_y": 2, "target_x": 100, "target_y": 200 }
            })
        );
        assert_eq!(
            out.value["kDown"],
            json!({
                "method": "press",
                "params": { "tab": "t42", "key": "Shift", "action": "down" }
            })
        );
        assert_eq!(
            out.value["kUp"],
            json!({
                "method": "press",
                "params": { "tab": "t42", "key": "Shift", "action": "up", "modifiers": ["control"] }
            })
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn external_cancel_aborts_running_script_cleanly() {
        let (_folder, client, server) = connect_mock("ext-cancel");
        let mgr = SessionManager::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = cancel.clone();

        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            cancel_trigger.store(true, Ordering::SeqCst);
        });

        let start = Instant::now();
        let err = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "while (true) {}".into(),
                    session: Some("cancel-session".into()),
                    reset: false,
                    timeout_ms: 30_000,
                    cancel: Some(cancel),
                },
            )
            .unwrap_err();
        trigger.join().unwrap();

        assert_eq!(err.code, code::REFUSED);
        assert_eq!(err.message, "Cancelled.");
        assert!(start.elapsed() < Duration::from_secs(3));

        // Session recovers cleanly on the next run.
        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "21 + 21".into(),
                    session: Some("cancel-session".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value, json!(42));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn browser_habits_work_in_scripts() {
        let (_folder, client, server) = connect_mock("habits");
        let mgr = SessionManager::new();

        let code = r##"
            const order = [];
            setTimeout(() => order.push("late"), 40);
            const dropped = setTimeout(() => order.push("cleared"), 10);
            clearTimeout(dropped);
            setTimeout((a, b) => order.push(a + b), 5, "ar", "gs");
            await new Promise((r) => setTimeout(r, 60));

            const page = await orbit.open("https://example.com");
            const t0 = Date.now();
            const paused = await page.wait({ timeout_ms: 30 });
            const waited = Date.now() - t0;
            const byText = await page.click("T-4821", { settle: false });
            const byRef = await page.click("e3", { settle: false });
            const byCss = await page.click("#go", { settle: false });
            return { order, paused, waited, byText: byText.clicked, byRef: byRef.clicked, byCss: byCss.clicked };
        "##;
        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: code.into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value["order"], json!(["args", "late"]));
        assert_eq!(out.value["paused"]["text"], json!("Waited 30 ms."));
        assert!(out.value["waited"].as_u64().unwrap() >= 25, "{}", out.value);
        assert_eq!(out.value["byText"]["locator"], json!("text=T-4821"));
        assert_eq!(out.value["byRef"]["ref"], json!("e3"));
        assert_eq!(out.value["byCss"]["locator"], json!("css:#go"));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn sdk_phase_7b_7c_helpers_and_receipts() {
        let (_folder, client, server) = connect_mock("7bc");
        let mgr = SessionManager::new();

        let code = r##"
            const page = await orbit.open("https://example.com");

            const wSel = await page.waitForSelector("#ready", { state: "visible", timeout_ms: 4000 });
            const wFn = await page.waitForFunction((n) => window.count >= n, 3, { timeout_ms: 3000 });

            const loc = page.locator("role:button[name='Save']", { strict: true });
            const locClick = await loc.click();
            const locType = await loc.type("hello");
            const locSelect = await loc.select(["a", "b"]);
            const locHover = await loc.hover();
            const locWait = await page.locator("css:.modal").waitFor({ state: "hidden" });

            const directClick = await page.click("text=Continue", { nth: 1 });
            const directType = await page.type("css:#email", "a@b.com", { clear: true });
            const directSelect = await page.select("css:#country", "US");
            const directHover = await page.hover("href:/docs");

            const cdpRes = await page.cdp("Page.getLayoutMetrics", { foo: 1 });
            const cookiesGet = await page.cookies(["https://example.com"]);
            const cookiesSet = await page.setCookies([{ name: "sid", value: "123" }]);
            const cookiesDel = await page.deleteCookies({ name: "sid", domain: "example.com" });
            const cookiesClear = await page.clearCookies();
            const stateExp = await page.exportStorageState();
            const stateImp = await page.importStorageState({ cookies: [] });
            const pdfRes = await page.pdf({ path: "/tmp/out.pdf", landscape: true, print_background: true, scale: 0.9 });
            const muteRes = await page.setAudioMuted(true);

            const netBody = await page.networkBody("req-1");
            const netHar = await page.exportHar({ save_as: "/tmp/out.har" });
            const netBlock = await page.blockUrls(["*.png"]);
            const netMock = await page.mockRoute([{ url_pattern: "*api*", status: 200, body: "{}" }]);
            const netClear = await page.clearNetworkRules();

            const taskRes = await orbit.task({ action: "create", label: "Research" });
            const handOffRes = await orbit.handOff("2FA required", { non_blocking: true });
            const relRes = await orbit.release({ summary: "done", keep: [page] });

            return {
                wSel,
                wFn,
                locClick,
                locType,
                locSelect,
                locHover,
                locWait,
                directClick,
                directType,
                directSelect,
                directHover,
                cdpRes,
                cookiesGet,
                cookiesSet,
                cookiesDel,
                cookiesClear,
                stateExp,
                stateImp,
                pdfRes,
                muteRes,
                netBody,
                netHar,
                netBlock,
                netMock,
                netClear,
                taskRes,
                handOffRes,
                relRes,
            };
        "##;

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: code.into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();

        assert_eq!(
            out.value["wSel"]["params"],
            json!({ "tab": "t42", "for": "selector", "value": "#ready", "state": "visible", "timeout_ms": 4000 })
        );
        assert_eq!(out.value["wFn"]["params"]["for"], json!("function"));
        assert!(out.value["wFn"]["params"]["value"]
            .as_str()
            .unwrap()
            .contains("window.count"));
        assert_eq!(out.value["wFn"]["params"]["arg"], json!(3));
        assert_eq!(out.value["wFn"]["params"]["timeout_ms"], json!(3000));

        assert_eq!(
            out.value["locClick"]["clicked"],
            json!({ "tab": "t42", "locator": "role:button[name='Save']", "strict": true })
        );
        assert_eq!(
            out.value["locClick"]["receipt"],
            json!({ "action": "click", "ok": true })
        );
        assert_eq!(
            out.value["locType"]["params"],
            json!({ "tab": "t42", "locator": "role:button[name='Save']", "strict": true, "text": "hello" })
        );
        assert_eq!(
            out.value["locSelect"]["params"],
            json!({ "tab": "t42", "locator": "role:button[name='Save']", "strict": true, "values": ["a", "b"] })
        );
        assert_eq!(
            out.value["locHover"]["params"],
            json!({ "tab": "t42", "locator": "role:button[name='Save']", "strict": true })
        );
        assert_eq!(
            out.value["locWait"]["params"],
            json!({ "tab": "t42", "for": "selector", "value": ".modal", "state": "hidden" })
        );

        assert_eq!(
            out.value["directClick"]["clicked"],
            json!({ "tab": "t42", "locator": "text=Continue", "nth": 1 })
        );
        assert_eq!(
            out.value["directType"]["params"],
            json!({ "tab": "t42", "locator": "css:#email", "text": "a@b.com", "clear": true })
        );
        assert_eq!(
            out.value["directSelect"]["params"],
            json!({ "tab": "t42", "locator": "css:#country", "values": ["US"] })
        );
        assert_eq!(
            out.value["directHover"]["params"],
            json!({ "tab": "t42", "locator": "href:/docs" })
        );
        assert_eq!(
            out.value["directType"]["receipt"],
            json!({ "method": "type" })
        );

        assert_eq!(
            out.value["cdpRes"]["params"],
            json!({ "tab": "t42", "method": "Page.getLayoutMetrics", "params": { "foo": 1 } })
        );
        assert_eq!(
            out.value["cookiesGet"]["params"],
            json!({ "tab": "t42", "action": "get", "urls": ["https://example.com"] })
        );
        assert_eq!(
            out.value["cookiesSet"]["params"],
            json!({ "tab": "t42", "action": "set", "cookies": [{ "name": "sid", "value": "123" }] })
        );
        assert_eq!(
            out.value["cookiesDel"]["params"],
            json!({ "tab": "t42", "action": "delete", "name": "sid", "domain": "example.com" })
        );
        assert_eq!(
            out.value["cookiesClear"]["params"],
            json!({ "tab": "t42", "action": "clear" })
        );
        assert_eq!(
            out.value["stateExp"]["params"],
            json!({ "tab": "t42", "action": "export_state" })
        );
        assert_eq!(
            out.value["stateImp"]["params"],
            json!({ "tab": "t42", "action": "import_state", "state": { "cookies": [] } })
        );
        assert_eq!(
            out.value["pdfRes"]["params"],
            json!({ "tab": "t42", "path": "/tmp/out.pdf", "landscape": true, "print_background": true, "scale": 0.9 })
        );
        assert_eq!(
            out.value["muteRes"]["params"],
            json!({ "tab": "t42", "muted": true })
        );

        assert_eq!(
            out.value["netBody"]["params"],
            json!({ "tab": "t42", "action": "body", "request_id": "req-1" })
        );
        assert_eq!(
            out.value["netHar"]["params"],
            json!({ "tab": "t42", "action": "har", "save_as": "/tmp/out.har" })
        );
        assert_eq!(
            out.value["netBlock"]["params"],
            json!({ "tab": "t42", "action": "block", "urls": ["*.png"] })
        );
        assert_eq!(
            out.value["netMock"]["params"],
            json!({ "tab": "t42", "action": "mock", "rules": [{ "url_pattern": "*api*", "status": 200, "body": "{}" }] })
        );
        assert_eq!(
            out.value["netClear"]["params"],
            json!({ "tab": "t42", "action": "clear_rules" })
        );

        assert_eq!(
            out.value["taskRes"]["params"],
            json!({ "action": "create", "label": "Research" })
        );
        assert_eq!(
            out.value["handOffRes"]["params"],
            json!({ "reason": "2FA required", "non_blocking": true })
        );
        assert_eq!(
            out.value["relRes"]["params"],
            json!({ "summary": "done", "keep": ["t42"] })
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    fn run_once(
        mgr: &SessionManager,
        client: &Arc<Client>,
        code: &str,
        timeout_ms: u64,
    ) -> Result<ScriptOutput, Error> {
        mgr.run(
            client.clone(),
            ScriptRequest {
                code: code.into(),
                session: None,
                reset: false,
                timeout_ms,
                cancel: None,
            },
        )
    }

    #[test]
    fn wrap_script_puts_the_script_after_its_prefix_lines() {
        let wrapped = wrap_script("MARK");
        assert_eq!(
            wrapped.lines().position(|line| line == "MARK"),
            Some(wrap_header_lines())
        );
    }

    #[test]
    fn a_throw_names_its_line_and_the_calls_that_finished() {
        let (_folder, client, server) = connect_mock("err-context");
        let mgr = SessionManager::new();

        let err = run_once(
            &mgr,
            &client,
            "const p = await orbit.open(\"https://example.com\");\n\
             const s = await p.snapshot();\n\
             await p.click(findRef(s, \"Sign in\"));\n\
             if (s.length > 0) {\n\
             \x20 throw new Error(\"no results\");\n\
             }",
            5_000,
        )
        .unwrap_err();
        assert_eq!(err.code, code::FAILED);
        assert!(err.message.starts_with("no results"), "{}", err.message);
        assert!(
            err.message
                .contains("at script line 5: throw new Error(\"no results\");"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains(
                "orbit calls completed before the failure: 3 (open (line 1), snapshot (line 2), click (line 3))"
            ),
            "{}",
            err.message
        );

        // A syntax error names its line too.
        let err = run_once(&mgr, &client, "const a = 1;\nconst b = ;\n", 5_000).unwrap_err();
        assert!(
            err.message.contains("at script line 2: const b = ;"),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains("orbit calls completed before the failure: 0"),
            "{}",
            err.message
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn a_failed_orbit_call_keeps_its_code_and_names_the_line_that_made_it() {
        let (_folder, client, server) = connect_mock("err-call-line");
        let mgr = SessionManager::new();

        let err = run_once(
            &mgr,
            &client,
            "const a = await orbit.call(\"echo\", { n: 1 });\n\
             // a comment, then a helper\n\
             async function step() { return orbit.call(\"fail_stopped\", {}); }\n\
             await step();",
            5_000,
        )
        .unwrap_err();
        assert_eq!(err.code, code::STOPPED);
        assert!(
            err.message.starts_with("The person closed the window."),
            "{}",
            err.message
        );
        // The innermost script frame: the helper's line.
        assert!(
            err.message
                .contains("at script line 3: async function step()"),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains("completed before the failure: 1 (echo (line 1))"),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains("orbit calls failed: fail_stopped (line 3)"),
            "{}",
            err.message
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn a_timeout_names_where_the_script_was() {
        let (_folder, client, server) = connect_mock("err-timeout");
        let mgr = SessionManager::new();

        // Waiting outside any call.
        let err = run_once(
            &mgr,
            &client,
            "await orbit.call(\"echo\", {});\nawait sleep(5000);",
            200,
        )
        .unwrap_err();
        assert!(
            err.message.starts_with("Script timed out after 200 ms"),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains("completed before the failure: 1 (echo (line 1))"),
            "{}",
            err.message
        );

        // Waiting on a call (last: the mock answers nothing else meanwhile).
        let err = run_once(
            &mgr,
            &client,
            "await orbit.call(\"echo\", {});\nawait orbit.call(\"slow_echo\", { ms: 1500 });",
            300,
        )
        .unwrap_err();
        // The call's own wait ends with the script's deadline, so the error is
        // either the call's or the timeout's; both name the line.
        assert!(err.message.contains("slow_echo"), "{}", err.message);
        assert!(
            err.message
                .contains("script line 2: await orbit.call(\"slow_echo\""),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains("completed before the failure: 1 (echo (line 1))"),
            "{}",
            err.message
        );

        // A busy loop is interrupted where it spins.
        let err = run_once(
            &mgr,
            &client,
            "let i = 0;\nwhile (true) {\n  i = Math.max(i, 1) + 1;\n}",
            200,
        )
        .unwrap_err();
        assert!(
            err.message.starts_with("Script timed out"),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains("near script line 3: i = Math.max(i, 1) + 1;"),
            "{}",
            err.message
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn failure_descriptions_stay_bounded() {
        let calls: Vec<CallRecord> = (0..500)
            .map(|id| CallRecord {
                id,
                method: format!("method_{id}"),
                line: Some(1),
                own: false,
                outcome: match id % 3 {
                    0 => CallOutcome::Done,
                    1 => CallOutcome::Failed,
                    _ => CallOutcome::Pending,
                },
            })
            .collect();
        let source = format!("{}\n", "x".repeat(50_000));
        let message = "m".repeat(50_000);
        let described = describe_failure(&message, false, &source, &source, "", "f.js", &calls);
        assert!(described.len() < 6_000, "{} bytes", described.len());
        assert!(described.contains("completed before the failure: 167 (...155 earlier, "));
        assert!(described.contains("at script line 1: xxx"));
        assert!(described.contains("method_498"));
        assert!(!described.contains("method_0 ("));
    }

    #[test]
    fn script_line_reads_the_innermost_frame_of_this_run_only() {
        let trace =
            "Error: x\n    at helper (<script#12>:9:3)\n    at <anonymous> (<script#1>:7:5)\n";
        let frame_line = |file: &str| {
            located::first_script_frame_in(trace, file)
                .and_then(|(line, _)| line.checked_sub(wrap_header_lines()))
        };
        assert_eq!(frame_line("<script#1>"), Some(3));
        assert_eq!(frame_line("<script#12>"), Some(5));
        assert_eq!(frame_line("<script#2>"), None);
    }

    #[test]
    fn a_huge_return_value_is_cut_with_a_note() {
        let (_folder, client, server) = connect_mock("big-return");
        let mgr = SessionManager::new();

        let out = run_once(&mgr, &client, "'x'.repeat(100000)", 5_000).unwrap();
        let text = out.value.as_str().unwrap();
        assert!(
            text.len() < crate::script::MAX_RETURN_BYTES + 512,
            "{} bytes",
            text.len()
        );
        assert!(
            text.contains("100002 bytes of JSON"),
            "{}",
            &text[text.len() - 300..]
        );
        assert!(
            text.contains("Filter, slice or summarize inside the script"),
            "{}",
            &text[text.len() - 300..]
        );

        let out = run_once(&mgr, &client, "[1, 2, 3]", 5_000).unwrap();
        assert_eq!(out.value, json!([1, 2, 3]));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn multi_run_error_in_run_1_helper_attributes_to_run_2_line() {
        let (_folder, client, server) = connect_mock("multi-run-err");
        let mgr = SessionManager::new();
        let run = |code: &str| {
            mgr.run(
                client.clone(),
                ScriptRequest {
                    code: code.into(),
                    session: Some("multi-run-err".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
        };

        // Run 1 defines a helper function that throws on line 2 of run 1.
        run("function helperBoom() {\n  throw new Error(\"boom from helper\");\n}").unwrap();

        // Run 2 calls that helper on line 2 of run 2.
        let err = run("const ok = 1;\nhelperBoom();").unwrap_err();
        assert_eq!(err.code, code::FAILED);
        assert!(
            err.message.starts_with("boom from helper"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("at script line 2: helperBoom();"),
            "expected run 2's line, got: {}",
            err.message
        );
        assert!(
            !err.message.contains("throw new Error"),
            "must not attribute to run 1's source: {}",
            err.message
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn page_url_and_title_follow_the_tab() {
        let (_folder, client, server) = connect_mock("page-url");
        let mgr = SessionManager::new();

        let out = run_once(
            &mgr,
            &client,
            r#"
                const p = orbit.page("t42");
                const seen = (label) => ({ label, url: p.url ?? null, title: p.title ?? null });
                const steps = [seen("handle")];
                await p.waitForLoad(100);
                steps.push(seen("waitForLoad"));
                await p.goto("https://example.com/next");
                steps.push(seen("goto"));
                await p.read();
                steps.push(seen("read"));
                await p.snapshot();
                steps.push(seen("snapshot without a header"));
                return steps;
            "#,
            5_000,
        )
        .unwrap();

        let seen = |i: usize| {
            (
                out.value[i]["url"].as_str().unwrap_or("<none>").to_string(),
                out.value[i]["title"]
                    .as_str()
                    .unwrap_or("<none>")
                    .to_string(),
            )
        };
        assert_eq!(seen(0), ("<none>".into(), "<none>".into()));
        assert_eq!(
            seen(1),
            ("https://example.com/landed".into(), "Landed".into())
        );
        assert_eq!(
            seen(2),
            ("https://example.com/next".into(), "Next Page".into())
        );
        assert_eq!(
            seen(3),
            ("https://example.com/read".into(), "Read Page".into())
        );
        assert_eq!(
            seen(4),
            ("https://example.com/read".into(), "Read Page".into())
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn page_ref_actions_forward_tab_id() {
        let (_folder, client, server) = connect_mock("page-tab-id");
        let mgr = SessionManager::new();

        let out = run_once(
            &mgr,
            &client,
            r#"
                const p = orbit.page("t42");
                const clicked = await p.click("e1");
                const typedFocused = await p.type("hello");
                const typedRef = await p.type("e2", "world");
                const selected = await p.select("e3", ["a", "b"]);
                const hovered = await p.hover("e4");
                return { clicked, typedFocused, typedRef, selected, hovered };
            "#,
            5_000,
        )
        .unwrap();

        assert_eq!(out.value["clicked"]["clicked"]["tab"], "t42");
        assert_eq!(out.value["clicked"]["clicked"]["ref"], "e1");
        assert_eq!(out.value["typedFocused"]["params"]["tab"], "t42");
        assert_eq!(out.value["typedFocused"]["params"]["text"], "hello");
        assert_eq!(out.value["typedRef"]["params"]["tab"], "t42");
        assert_eq!(out.value["typedRef"]["params"]["ref"], "e2");
        assert_eq!(out.value["typedRef"]["params"]["text"], "world");
        assert_eq!(out.value["selected"]["params"]["tab"], "t42");
        assert_eq!(out.value["selected"]["params"]["ref"], "e3");
        assert_eq!(out.value["hovered"]["params"]["tab"], "t42");
        assert_eq!(out.value["hovered"]["params"]["ref"], "e4");

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn orbit_take_over_forwards_window_space_and_tab_ids() {
        let (_folder, client, server) = connect_mock("take-over-ids");
        let mgr = SessionManager::new();

        let out = run_once(
            &mgr,
            &client,
            r#"
                const legacy = await orbit.takeOver("need auth", "Work");
                const withOpts = await orbit.takeOver("need auth", {
                    space: "Work",
                    window_id: "w2",
                    space_id: "s3",
                    tab_id: "t4",
                });
                const objOnly = await orbit.takeOver({
                    reason: "inspect tab",
                    window_id: "w5",
                    space_id: "s6",
                    tab_id: "t7",
                });
                return { legacy, withOpts, objOnly };
            "#,
            5_000,
        )
        .unwrap();

        assert_eq!(
            out.value["legacy"]["params"],
            json!({ "reason": "need auth", "space": "Work" })
        );
        assert_eq!(
            out.value["withOpts"]["params"],
            json!({
                "reason": "need auth",
                "space": "Work",
                "window_id": "w2",
                "space_id": "s3",
                "tab_id": "t4",
            })
        );
        assert_eq!(
            out.value["objOnly"]["params"],
            json!({
                "reason": "inspect tab",
                "window_id": "w5",
                "space_id": "s6",
                "tab_id": "t7",
            })
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn sdk_native_tools_forward_expected_payloads() {
        let (_folder, client, server) = connect_mock("sdk-native-tools");
        let mgr = SessionManager::new();

        let code = r#"
            const sp = await orbit.space({ action: "create", name: "Work", theme: "ocean" });
            const spStr = await orbit.space("list_tabs");
            const spl = await orbit.split({ action: "join", tab: "t1", other_tab: "t2", side: "right" });
            const pn = await orbit.pins({ action: "folder_create", name: "Docs" });
            const hi = await orbit.history({ action: "search", query: "orbit", limit: 10 });
            const ex = await orbit.extensions({ action: "set_enabled", id: "abc", enabled: false });
            const dl = await orbit.downloads({ action: "pause", id: 7 });
            return { sp, spStr, spl, pn, hi, ex, dl };
        "#;

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: code.into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();

        assert_eq!(
            out.value["sp"],
            json!({
                "method": "space",
                "params": { "action": "create", "name": "Work", "theme": "ocean" }
            })
        );
        assert_eq!(
            out.value["spStr"],
            json!({
                "method": "space",
                "params": { "action": "list_tabs" }
            })
        );
        assert_eq!(
            out.value["spl"],
            json!({
                "method": "split",
                "params": { "action": "join", "tab": "t1", "other_tab": "t2", "side": "right" }
            })
        );
        assert_eq!(
            out.value["pn"],
            json!({
                "method": "pins",
                "params": { "action": "folder_create", "name": "Docs" }
            })
        );
        assert_eq!(
            out.value["hi"],
            json!({
                "method": "history",
                "params": { "action": "search", "query": "orbit", "limit": 10 }
            })
        );
        assert_eq!(
            out.value["ex"],
            json!({
                "method": "extensions",
                "params": { "action": "set_enabled", "id": "abc", "enabled": false }
            })
        );
        assert_eq!(
            out.value["dl"],
            json!({
                "method": "downloads",
                "params": { "action": "pause", "id": 7 }
            })
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn wait_for_control_extends_default_timeout_but_respects_explicit_short_timeout() {
        let (_folder, client, server) = connect_mock("wait-control-timeout");

        // 1. Default timeout (60 s) extends deadline for orbit.waitForControl(120_000).
        let mut engine = JsEngine::new(Arc::new(AtomicBool::new(false))).unwrap();
        let before = Instant::now();
        let out = engine
            .execute(
                client.clone(),
                &ScriptRequest {
                    code: "return await orbit.waitForControl(120_000);".into(),
                    session: None,
                    reset: false,
                    timeout_ms: DEFAULT_TIMEOUT_MS,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value["method"], json!("wait_for_control"));
        let extended_deadline = engine.state.lock().unwrap().deadline;
        assert!(
            extended_deadline.saturating_duration_since(before) >= Duration::from_secs(120),
            "expected deadline to extend >= 120s, got {:?}",
            extended_deadline.saturating_duration_since(before)
        );

        // 2. Explicit short timeout_ms: 200 is NOT extended and times out near 200 ms.
        let mgr = SessionManager::new();
        let t0 = Instant::now();
        let err = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "return await orbit.call('wait_for_control', { timeout_ms: 120000, delay_ms: 600 });".into(),
                    session: None,
                    reset: false,
                    timeout_ms: 200,
                    cancel: None,
                },
            )
            .unwrap_err();
        let elapsed = t0.elapsed();
        assert_eq!(err.code, code::FAILED);
        assert!(
            err.message.contains("timed out"),
            "unexpected error message: {}",
            err.message
        );
        assert!(
            elapsed < Duration::from_millis(1_500),
            "explicit 200ms timeout took too long: {elapsed:?}"
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn session_manager_evicts_idle_session_after_ttl() {
        let (_folder, client, server) = connect_mock("idle-ttl");
        let mgr = SessionManager::with_limits(Duration::from_millis(80), 2);

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "globalThis.ttlMarker = 42; return ttlMarker;".into(),
                    session: Some("s-ttl".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value, json!(42));

        thread::sleep(Duration::from_millis(180));

        let after = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "return typeof globalThis.ttlMarker;".into(),
                    session: Some("s-ttl".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(after.value, json!("undefined"));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn session_manager_evicts_lru_idle_session_at_capacity() {
        let (_folder, client, server) = connect_mock("lru-evict");
        let mgr = SessionManager::with_limits(Duration::from_secs(60), 2);

        let run_in = |sess: &str, code: &str| {
            mgr.run(
                client.clone(),
                ScriptRequest {
                    code: code.into(),
                    session: Some(sess.into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap()
            .value
        };

        assert_eq!(
            run_in("s1", "globalThis.tag = 's1'; return tag;"),
            json!("s1")
        );
        thread::sleep(Duration::from_millis(5));
        assert_eq!(
            run_in("s2", "globalThis.tag = 's2'; return tag;"),
            json!("s2")
        );
        thread::sleep(Duration::from_millis(5));
        // Touch s1 so s2 becomes the least-recently-used idle session.
        assert_eq!(run_in("s1", "return globalThis.tag;"), json!("s1"));
        thread::sleep(Duration::from_millis(5));
        // Creating s3 should evict s2, keeping s1.
        assert_eq!(
            run_in("s3", "globalThis.tag = 's3'; return tag;"),
            json!("s3")
        );

        assert_eq!(run_in("s1", "return globalThis.tag;"), json!("s1"));
        assert_eq!(
            run_in("s2", "return typeof globalThis.tag;"),
            json!("undefined")
        );

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn orbit_help_runs_in_process() {
        let (_folder, client, server) = connect_mock("help");
        let mgr = SessionManager::new();

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "return { full: orbit.help(), nav: orbit.help('nav'), topics: orbit.help('topics') };".into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert!(out.value["full"]
            .as_str()
            .unwrap()
            .contains("declare const orbit:"));
        assert!(out.value["nav"]
            .as_str()
            .unwrap()
            .contains("goto(url: string)"));
        assert!(out.value["topics"]
            .as_str()
            .unwrap()
            .contains("Sedna Script SDK Topics:"));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn inline_image_passthrough_exceeds_32kb() {
        let (_folder, client, server) = connect_mock("inline-image");
        let mgr = SessionManager::new();

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "const p = await orbit.open('https://example.com'); return await p.screenshot();".into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();

        let img = out
            .image
            .as_ref()
            .expect("inline image should be extracted");
        assert_eq!(img["data"].as_str().unwrap().len(), 45_000);
        assert_eq!(img["mime"], json!("image/png"));
        assert_eq!(out.value, json!({}));
        let tool_val = out.to_tool_value();
        assert!(tool_val.get("text").is_none());
        assert_eq!(tool_val["image"]["data"].as_str().unwrap().len(), 45_000);

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn sdk_base64_and_url_polyfills_work() {
        let (_folder, client, server) = connect_mock("polyfills");
        let mgr = SessionManager::new();
        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: r#"
                        const enc = btoa("hello\xff");
                        const dec = atob(enc);
                        const u = new URL("/docs?a=1&b=2#sec", "https://example.com:443/base/");
                        u.searchParams.append("c", "hi there");
                        u.searchParams.set("a", "9");
                        const rel = u.href;
                        let badBtoa = false;
                        try { btoa("\u2603"); } catch (_) { badBtoa = true; }
                        let badUrl = false;
                        try { new URL("not a url"); } catch (_) { badUrl = true; }
                        return { enc, dec, origin: u.origin, port: u.port, rel, badBtoa, badUrl };
                    "#
                    .into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value["enc"], json!("aGVsbG//"));
        assert_eq!(out.value["dec"], json!("hello\u{00ff}"));
        assert_eq!(out.value["origin"], json!("https://example.com"));
        assert_eq!(out.value["port"], json!(""));
        assert_eq!(
            out.value["rel"],
            json!("https://example.com/docs?a=9&b=2&c=hi+there#sec")
        );
        assert_eq!(out.value["badBtoa"], json!(true));
        assert_eq!(out.value["badUrl"], json!(true));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn error_message_containing_interrupted_is_not_misclassified_as_timeout() {
        let (_folder, client, server) = connect_mock("not-timeout-interrupted");
        let mgr = SessionManager::new();

        mgr.run(
            client.clone(),
            ScriptRequest {
                code: "const kept = 99;".into(),
                session: Some("keep-sess".into()),
                reset: false,
                timeout_ms: 5_000,
                cancel: None,
            },
        )
        .unwrap();

        let err = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "throw new Error('download interrupted by peer');".into(),
                    session: Some("keep-sess".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap_err();
        assert_eq!(err.code, code::FAILED);
        assert!(
            err.message.contains("download interrupted by peer"),
            "unexpected error: {err}"
        );
        assert!(
            !err.message.contains("timed out"),
            "user error containing 'interrupted' must not be misclassified as timeout: {err}"
        );

        // Session must NOT be tainted after a normal JS error.
        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "kept".into(),
                    session: Some("keep-sess".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value, json!(99));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn nul_bytes_in_script_or_session_name_are_rejected_without_panicking() {
        let (_folder, client, server) = connect_mock("nul-guard");
        let mgr = SessionManager::new();

        let bad_code = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "1 + 2\0".into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap_err();
        assert_eq!(bad_code.code, code::BAD_REQUEST);

        let bad_sess = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "1 + 2".into(),
                    session: Some("bad\0session".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap_err();
        assert_eq!(bad_sess.code, code::BAD_REQUEST);

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn unhandled_promise_rejection_is_surfaced_while_handled_rejection_succeeds() {
        let (_folder, client, server) = connect_mock("rejection-tracker");
        let mgr = SessionManager::new();

        let err = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "Promise.reject(new Error('bg boom')); return 'ok';".into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap_err();
        assert_eq!(err.code, code::FAILED);
        assert!(
            err.message.contains("Unhandled promise rejection") && err.message.contains("bg boom"),
            "expected unhandled rejection error, got: {err}"
        );

        let ok = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "const p = Promise.reject(new Error('caught')); p.catch(() => {}); return 'ok';".into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(ok.value, json!("ok"));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn transformed_line_comment_hoisting_asi_and_ternary_destructuring_execute_in_quickjs() {
        let (_folder, client, server) = connect_mock("transform-exec");
        let mgr = SessionManager::new();

        let comment_out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "1 + 2 // trailing note\n;".into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(comment_out.value, json!(3));

        let hoist_out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "const r = add(2, 3);\nfunction add(a, b) { return a + b; }\n[r].map(x => x * 2)".into(),
                    session: Some("hoist-sess".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(hoist_out.value, json!([10]));

        let persist_fn = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "const { a = true ? 10 : 20 } = {}; add(a, 5)".into(),
                    session: Some("hoist-sess".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(persist_fn.value, json!(15));

        let persist_var = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: "a".into(),
                    session: Some("hoist-sess".into()),
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(persist_var.value, json!(10));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn sdk_watch_maps_timeout_ms_and_tabs_expose_showing() {
        let (_folder, client, server) = connect_mock("watch-showing");
        let mgr = SessionManager::new();

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code: r#"
                        const tabs = await orbit.tabs();
                        const shown = tabs.find((t) => t.showing);
                        const w = await shown.watch(
                            [{ kind: "selector", value: ".done", state: "visible" }],
                            { timeoutMs: 3210 }
                        );
                        return { id: shown.id, showing: shown.showing, watchParams: w.params };
                    "#
                    .into(),
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();
        assert_eq!(out.value["id"], json!("t42"));
        assert_eq!(out.value["showing"], json!(true));
        assert_eq!(out.value["watchParams"]["timeout_ms"], json!(3210));
        assert!(out.value["watchParams"].get("timeoutMs").is_none());

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn pa_sdk_context_auth_collect_and_deliver() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hook_url = format!("http://{addr}/pa-hook");
        let hook_thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 1024];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = pos + 4;
                        header_end = Some(end);
                        for line in String::from_utf8_lossy(&raw[..end]).lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if raw.len() >= end + content_len {
                        break;
                    }
                }
            }
            let reply =
                "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            String::from_utf8_lossy(&raw).to_string()
        });

        let (_folder, client, server) = connect_mock("pa-sdk");
        let mgr = SessionManager::new();

        let code = format!(
            r#"
            const calls = [];
            const origStart = globalThis.__orbit_start;
            let authCheckCount = 0;
            globalThis.__orbit_start = (id, method, paramsJson) => {{
                const params = JSON.parse(paramsJson || "{{}}");
                calls.push({{ method, params }});
                const reply = (v) => Promise.resolve().then(() => __orbit_resolve(id, JSON.stringify(v)));
                if (method === "spaces") return reply({{ spaces: [{{ id: 1, name: "Work", profile: "Work" }}] }});
                if (method === "cookies" && params.action === "domains") return reply({{ domains: [{{ domain: "example.com", has_session_hint: true }}] }});
                if (method === "auth" && params.action === "list") return reply({{ vault_available: true, credentials: [{{ id: "cred_1", domain: "example.com" }}] }});
                if (method === "auth" && params.action === "login") return reply({{ ok: true }});
                if (method === "open") return reply({{ tab: "t99", url: params.url, title: "Example" }});
                if (method === "eval") {{
                    authCheckCount += 1;
                    if (authCheckCount === 1) {{
                        return reply({{ value: {{ authenticated: false, state: "login_required", reason: "Password", url: "https://example.com/login", title: "Sign in" }} }});
                    }}
                    return reply({{ value: {{ authenticated: true, state: "authenticated", reason: "ok", url: "https://example.com/app", title: "App" }} }});
                }}
                if (method === "read") return reply({{ text: "hello world" }});
                if (method === "describe") return reply({{ forms: [] }});
                if (method === "collections") return reply({{ tables: [] }});
                if (method === "close_tab") return reply({{ ok: true }});
                return origStart(id, method, paramsJson, "");
            }};

            const ctx = await orbit.context();
            const collected = await orbit.collect("https://example.com/app", {{
                mode: "page",
                auth: "handoff",
                autoLogin: true,
                deliver: {{ url: {hook_url:?}, secret: "sec123" }},
            }});
            const helpAuth = orbit.help("auth");
            const helpCollect = orbit.help("collect");
            const helpDeliver = orbit.help("deliver");
            return {{
                ctx,
                collected,
                helpAuth,
                helpCollect,
                helpDeliver,
                closedTab: calls.some((c) => c.method === "close_tab" && c.params.tab === "t99"),
                autoLoggedIn: calls.some((c) => c.method === "auth" && c.params.action === "login" && c.params.id === "cred_1"),
            }};
            "#
        );

        let out = mgr
            .run(
                client.clone(),
                ScriptRequest {
                    code,
                    session: None,
                    reset: false,
                    timeout_ms: 5_000,
                    cancel: None,
                },
            )
            .unwrap();

        let captured_req = hook_thread.join().unwrap();
        assert!(captured_req
            .to_ascii_lowercase()
            .contains("x-sedna-signature-256: sha256="));

        assert_eq!(
            out.value["ctx"]["domains"][0]["domain"],
            json!("example.com")
        );
        assert_eq!(
            out.value["ctx"]["vault"]["credentials"][0]["id"],
            json!("cred_1")
        );
        assert_eq!(out.value["collected"]["ok"], json!(true));
        assert_eq!(out.value["collected"]["count"], json!(1));
        assert_eq!(
            out.value["collected"]["items"][0]["text"],
            json!("hello world")
        );
        assert_eq!(out.value["collected"]["delivery"]["ok"], json!(true));
        assert_eq!(out.value["collected"]["delivery"]["status"], json!(200));
        assert!(
            out.value["helpAuth"]
                .as_str()
                .unwrap()
                .contains("authState"),
            "helpAuth={:?}",
            out.value["helpAuth"]
        );
        assert!(
            out.value["helpCollect"]
                .as_str()
                .unwrap()
                .contains("collect("),
            "helpCollect={:?}",
            out.value["helpCollect"]
        );
        assert!(
            out.value["helpDeliver"]
                .as_str()
                .unwrap()
                .contains("deliver("),
            "helpDeliver={:?}",
            out.value["helpDeliver"]
        );
        assert_eq!(out.value["closedTab"], json!(true));
        assert_eq!(out.value["autoLoggedIn"], json!(true));

        mgr.close_all();
        drop(client);
        server.join().unwrap();
    }
}
