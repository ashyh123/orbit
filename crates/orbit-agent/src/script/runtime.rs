//! Embedded QuickJS-NG (`rquickjs`) session manager and per-session event loop.
//!
//! Each persistent script session owns a dedicated OS thread (`orbit-js-<name>`)
//! because `rquickjs::Runtime` and `rquickjs::Context` are `!Send`. Ephemeral
//! runs (`session: None`) execute directly on the caller thread and tear down
//! immediately upon completion.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use rquickjs::{context::EvalOptions, Context, Ctx, Function, Runtime, Value as JsValue};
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

/// Manages persistent and ephemeral QuickJS-NG script execution sessions.
pub struct SessionManager {
    sessions: Mutex<HashMap<String, SessionHandle>>,
}

struct SessionHandle {
    tx: mpsc::Sender<SessionCommand>,
    cancelled: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

enum SessionCommand {
    Run {
        client: Arc<Client>,
        req: ScriptRequest,
        reply: mpsc::Sender<Result<ScriptOutput, Error>>,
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
    cancel: Option<Arc<AtomicBool>>,
    completion_tx: mpsc::Sender<Completion>,
    timers: Vec<(Instant, u64)>,
    logs: Vec<String>,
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

/// One Orbit call a script made, kept to explain a failed run.
#[derive(Debug, Clone)]
struct CallRecord {
    id: u64,
    method: String,
    /// The script line that made the call, when its stack showed it.
    line: Option<usize>,
    outcome: CallOutcome,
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
    /// Creates an empty session manager.
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Executes `req` against `client`, reusing or creating a persistent session
    /// thread when `req.session` is `Some`, or running in an ephemeral thread when `None`.
    pub fn run(&self, client: Arc<Client>, req: ScriptRequest) -> Result<ScriptOutput, Error> {
        let Some(session_name) = req.session.clone().filter(|s| !s.is_empty()) else {
            return run_ephemeral(client, req);
        };

        let (reply_tx, reply_rx) = mpsc::channel();
        let cmd = SessionCommand::Run {
            client,
            req,
            reply: reply_tx,
        };

        {
            let mut map = self.lock_sessions();
            let pending_cmd = if let Some(handle) = map.get(&session_name) {
                match handle.tx.send(cmd) {
                    Ok(()) => None,
                    Err(mpsc::SendError(returned_cmd)) => {
                        if let Some(mut dead) = map.remove(&session_name) {
                            if let Some(jh) = dead.handle.take() {
                                let _ = jh.join();
                            }
                        }
                        Some(returned_cmd)
                    }
                }
            } else {
                Some(cmd)
            };

            if let Some(cmd) = pending_cmd {
                let handle = spawn_session_thread(&session_name)?;
                handle.tx.send(cmd).map_err(|_| {
                    Error::new(code::FAILED, "Failed to dispatch to script session")
                })?;
                map.insert(session_name.clone(), handle);
            }
        }

        reply_rx.recv().map_err(|_| {
            Error::new(
                code::FAILED,
                format!("Script session {session_name:?} closed while running."),
            )
        })?
    }

    /// Closes all active persistent sessions and joins their threads.
    pub fn close_all(&self) {
        let handles: Vec<SessionHandle> = {
            let mut map = self.lock_sessions();
            map.drain().map(|(_, h)| h).collect()
        };
        for mut h in handles {
            h.cancelled.store(true, Ordering::Relaxed);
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

fn spawn_session_thread(name: &str) -> Result<SessionHandle, Error> {
    let (tx, rx) = mpsc::channel::<SessionCommand>();
    let cancelled = Arc::new(AtomicBool::new(false));
    let thread_cancelled = cancelled.clone();
    let thread_name = format!("orbit-js-{name}");

    let handle = thread::Builder::new()
        .name(thread_name)
        .spawn(move || session_thread_main(rx, thread_cancelled))
        .map_err(|e| Error::new(code::FAILED, format!("Failed to spawn session thread: {e}")))?;

    Ok(SessionHandle {
        tx,
        cancelled,
        handle: Some(handle),
    })
}

fn session_thread_main(rx: mpsc::Receiver<SessionCommand>, cancelled: Arc<AtomicBool>) {
    let mut engine: Option<JsEngine> = None;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            SessionCommand::Run { client, req, reply } => {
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
            SessionCommand::Close => {
                drop(engine);
                break;
            }
        }
    }
}

struct JsEngine {
    _rt: Runtime,
    ctx: Context,
    state: Arc<Mutex<RunState>>,
    completion_rx: mpsc::Receiver<Completion>,
    base_instant: Instant,
    deadline_ms: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
    tainted: bool,
}

impl JsEngine {
    fn new(cancelled: Arc<AtomicBool>) -> Result<Self, Error> {
        let rt = Runtime::new()
            .map_err(|e| Error::new(code::FAILED, format!("QuickJS Runtime::new failed: {e}")))?;
        rt.set_memory_limit(MEMORY_LIMIT_BYTES);
        rt.set_max_stack_size(MAX_STACK_SIZE_BYTES);

        let base_instant = Instant::now();
        let deadline_ms = Arc::new(AtomicU64::new(0));
        {
            let dl = deadline_ms.clone();
            let cancel = cancelled.clone();
            rt.set_interrupt_handler(Some(Box::new(move || {
                if cancel.load(Ordering::Relaxed) {
                    return true;
                }
                let limit = dl.load(Ordering::Relaxed);
                limit != 0 && (base_instant.elapsed().as_millis() as u64) >= limit
            })));
        }

        let ctx = Context::full(&rt)
            .map_err(|e| Error::new(code::FAILED, format!("QuickJS Context::full failed: {e}")))?;

        let (completion_tx, completion_rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(RunState {
            run_gen: 0,
            script_file: String::new(),
            calls: Vec::new(),
            in_flight_calls: HashMap::new(),
            client: None,
            deadline: Instant::now(),
            cancel: None,
            completion_tx,
            timers: Vec::new(),
            logs: Vec::new(),
        }));

        register_host_bindings(&ctx, &state)?;
        eval_sdk(&ctx)?;

        Ok(Self {
            _rt: rt,
            ctx,
            state,
            completion_rx,
            base_instant,
            deadline_ms,
            cancelled,
            tainted: false,
        })
    }

    fn set_interrupt_handler(&self, external_cancel: Option<Arc<AtomicBool>>) {
        let dl = self.deadline_ms.clone();
        let cancel = self.cancelled.clone();
        let base_instant = self.base_instant;
        self._rt.set_interrupt_handler(Some(Box::new(move || {
            if cancel.load(Ordering::Relaxed) {
                return true;
            }
            if let Some(ext) = external_cancel.as_ref() {
                if ext.load(Ordering::SeqCst) {
                    return true;
                }
            }
            let limit = dl.load(Ordering::Relaxed);
            limit != 0 && (base_instant.elapsed().as_millis() as u64) >= limit
        })));
    }

    fn execute(&mut self, client: Arc<Client>, req: &ScriptRequest) -> Result<ScriptOutput, Error> {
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
            st.cancel = req.cancel.clone();
            st.timers.clear();
            st.logs.clear();
            (st.run_gen, st.script_file.clone())
        };

        let now_ms = self.base_instant.elapsed().as_millis() as u64;
        self.deadline_ms
            .store(now_ms.saturating_add(timeout_ms).max(1), Ordering::Relaxed);
        self.set_interrupt_handler(req.cancel.clone());

        let body = transform::transform_script(&req.code);
        let wrapped = wrap_script(&body);

        let run_result = self.run_loop(
            &wrapped,
            &script_file,
            current_gen,
            deadline,
            req.cancel.as_deref(),
        );

        // Always disarm the interrupt deadline, cancel any remaining in-flight
        // calls, and detach the client/timers.
        self.deadline_ms.store(0, Ordering::Relaxed);
        self.set_interrupt_handler(None);
        let (client_opt, remaining_calls, logs, calls) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let client_opt = st.client.take();
            st.cancel = None;
            st.timers.clear();
            let remaining_calls: Vec<InFlightCall> =
                st.in_flight_calls.drain().map(|(_, c)| c).collect();
            (
                client_opt,
                remaining_calls,
                std::mem::take(&mut st.logs),
                std::mem::take(&mut st.calls),
            )
        };
        if let Some(client) = client_opt {
            for call in remaining_calls {
                client.cancel_pending(call.req_id);
            }
        }

        let duration_ms = start.elapsed().as_millis() as u64;
        match run_result {
            Ok(value) => Ok(ScriptOutput {
                value: super::bound_return_value(value),
                logs,
                duration_ms,
            }),
            Err(RunFailure::Timeout { trace }) => {
                self.tainted = true;
                Err(Error::new(
                    code::FAILED,
                    describe_failure(
                        &format!("Script timed out after {timeout_ms} ms"),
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

    fn run_loop(
        &self,
        wrapped: &str,
        script_file: &str,
        current_gen: u64,
        deadline: Instant,
        ext_cancel: Option<&AtomicBool>,
    ) -> Result<Value, RunFailure> {
        let is_ext_cancelled = || ext_cancel.is_some_and(|c| c.load(Ordering::SeqCst));

        // Initial evaluation of the async IIFE wrapper.
        let eval_res = self.ctx.with(|ctx| -> Result<(), RunFailure> {
            let mut options = EvalOptions::default();
            options.filename = Some(script_file.to_string());
            match ctx.eval_with_options::<(), _>(wrapped, options) {
                Ok(()) => Ok(()),
                Err(_) => Err(self.classify(extract_caught_error(&ctx), deadline, ext_cancel)),
            }
        });
        eval_res?;

        loop {
            // 1. Drain all pending QuickJS jobs.
            let drain_res = self.ctx.with(|ctx| -> Result<(), RunFailure> {
                match ctx.drain_jobs() {
                    Ok(()) => Ok(()),
                    Err(job_err) => {
                        Err(self.classify(extract_job_error(&ctx, job_err), deadline, ext_cancel))
                    }
                }
            });
            drain_res?;

            // 2. Check whether the async IIFE has settled.
            if let Some(settled) = check_run_done(&self.ctx)? {
                return settled;
            }

            // 3. Check cancellation and deadline.
            if is_ext_cancelled() {
                return Err(RunFailure::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline || self.cancelled.load(Ordering::Relaxed) {
                return Err(RunFailure::Timeout {
                    trace: String::new(),
                });
            }

            // 4. Fire any expired sleep timers.
            let expired = take_expired_timers(&self.state, now);
            if !expired.is_empty() {
                for id in expired {
                    call_orbit_resolve(&self.ctx, id, "null")?;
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
                    call_orbit_reject(&self.ctx, id, code::FAILED, &msg)?;
                }
                continue;
            }

            // 5. Sleep on completion channel until next timer, call deadline, or run deadline.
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
                            call_orbit_resolve(&self.ctx, id, &json_str)?;
                        }
                        Err(err) => {
                            call_orbit_reject(&self.ctx, id, &err.code, &err.message)?;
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
        } else if Instant::now() >= deadline
            || self.cancelled.load(Ordering::Relaxed)
            || exc.message.contains("interrupted")
        {
            RunFailure::Timeout { trace: exc.stack }
        } else {
            RunFailure::JsError {
                err: Error::new(code::FAILED, exc.message),
                trace: exc.stack,
            }
        }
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
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let call_timeout = match crate::tools::find(&method) {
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
        let matching: Vec<&CallRecord> = calls.iter().filter(|c| c.outcome == outcome).collect();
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

fn call_orbit_resolve(ctx: &Context, id: u64, json_str: &str) -> Result<(), RunFailure> {
    ctx.with(|ctx| {
        let func: Function = ctx
            .globals()
            .get("__orbit_resolve")
            .map_err(|e| RunFailure::failed(format!("Missing __orbit_resolve: {e}")))?;
        match func.call::<_, ()>((id, json_str)) {
            Ok(()) => Ok(()),
            Err(_) => Err(RunFailure::failed(extract_caught_error(&ctx).message)),
        }
    })
}

fn call_orbit_reject(
    ctx: &Context,
    id: u64,
    err_code: &str,
    message: &str,
) -> Result<(), RunFailure> {
    ctx.with(|ctx| {
        let func: Function = ctx
            .globals()
            .get("__orbit_reject")
            .map_err(|e| RunFailure::failed(format!("Missing __orbit_reject: {e}")))?;
        match func.call::<_, ()>((id, err_code, message)) {
            Ok(()) => Ok(()),
            Err(_) => Err(RunFailure::failed(extract_caught_error(&ctx).message)),
        }
    })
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
                    "snapshot" => Reply::ok(
                        req.id,
                        json!({
                            "text": "button \"Sign in\" [ref=e1]\nlink \"Docs\" [ref=e2]",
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
                    "wait" | "type" | "select" | "hover" | "cdp" | "cookies" | "pdf"
                    | "set_audio_muted" | "network" | "task" | "release" | "hand_off"
                    | "take_over" => Reply::ok(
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
}
