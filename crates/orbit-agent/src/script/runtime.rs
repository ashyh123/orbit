//! Embedded QuickJS-NG (`rquickjs`) session manager and per-session event loop.
//!
//! Each persistent script session owns a dedicated OS thread (`orbit-js-<name>`)
//! because `rquickjs::Runtime` and `rquickjs::Context` are `!Send`. Ephemeral
//! runs (`session: None`) execute on a short-lived thread that tears down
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
    Reset {
        reply: mpsc::Sender<()>,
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

struct RunState {
    run_gen: u64,
    client: Option<Arc<Client>>,
    deadline: Instant,
    cancel: Option<Arc<AtomicBool>>,
    completion_tx: mpsc::Sender<Completion>,
    timers: Vec<(Instant, u64)>,
    logs: Vec<String>,
}

enum RunFailure {
    Timeout,
    Cancelled,
    JsError(Error),
    /// The user's script threw; mapped onto its source in `execute`.
    Thrown(Thrown),
}

/// What a script threw, before it is placed in the user's source.
#[derive(Debug, Clone, PartialEq)]
struct Thrown {
    code: String,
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

    /// Resets a persistent session's JavaScript runtime and context, if active.
    pub fn reset(&self, session: &str) {
        let tx = {
            let map = self.lock_sessions();
            map.get(session).map(|h| h.tx.clone())
        };
        if let Some(tx) = tx {
            let (reply_tx, reply_rx) = mpsc::channel();
            if tx.send(SessionCommand::Reset { reply: reply_tx }).is_ok() {
                let _ = reply_rx.recv();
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
    let (reply_tx, reply_rx) = mpsc::channel();
    let jh = thread::Builder::new()
        .name("orbit-js-oneshot".into())
        .spawn(move || {
            let cancelled = Arc::new(AtomicBool::new(false));
            let res = match JsEngine::new(cancelled) {
                Ok(mut engine) => engine.execute(client, &req),
                Err(err) => Err(err),
            };
            let _ = reply_tx.send(res);
        })
        .map_err(|e| Error::new(code::FAILED, format!("Failed to spawn script thread: {e}")))?;

    let outcome = reply_rx.recv().map_err(|_| {
        Error::new(
            code::FAILED,
            "Ephemeral script thread exited without replying.",
        )
    })?;
    let _ = jh.join();
    outcome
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
                    // Rebuild fresh engine immediately after a timeout/taint so the
                    // next run starts clean.
                    engine = JsEngine::new(cancelled.clone()).ok();
                }
                let _ = reply.send(result);
            }
            SessionCommand::Reset { reply } => {
                engine = JsEngine::new(cancelled.clone()).ok();
                let _ = reply.send(());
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

        let current_gen = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.run_gen = st.run_gen.wrapping_add(1);
            st.client = Some(client);
            st.deadline = deadline;
            st.cancel = req.cancel.clone();
            st.timers.clear();
            st.logs.clear();
            st.run_gen
        };

        let now_ms = self.base_instant.elapsed().as_millis() as u64;
        self.deadline_ms
            .store(now_ms.saturating_add(timeout_ms).max(1), Ordering::Relaxed);
        self.set_interrupt_handler(req.cancel.clone());

        let body = transform::transform_script(&req.code);
        let wrapped = wrap_script(&body);

        let run_result = self.run_loop(&wrapped, current_gen, deadline, req.cancel.as_deref());

        // Always disarm the interrupt deadline and detach the client/timers.
        self.deadline_ms.store(0, Ordering::Relaxed);
        self.set_interrupt_handler(None);
        let logs = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.client = None;
            st.cancel = None;
            st.timers.clear();
            std::mem::take(&mut st.logs)
        };

        let duration_ms = start.elapsed().as_millis() as u64;
        match run_result {
            Ok(value) => Ok(ScriptOutput {
                value,
                logs,
                duration_ms,
            }),
            Err(RunFailure::Timeout) => {
                self.tainted = true;
                Err(Error::new(
                    code::FAILED,
                    format!("Script timed out after {timeout_ms} ms"),
                ))
            }
            Err(RunFailure::Cancelled) => {
                self.tainted = true;
                Err(Error::new(code::REFUSED, "Cancelled."))
            }
            Err(RunFailure::JsError(err)) => Err(err),
            Err(RunFailure::Thrown(thrown)) => Err(Error::new(
                &thrown.code,
                located::describe_in(
                    &located::script_file_for_gen(current_gen),
                    &thrown.message,
                    &thrown.stack,
                    &body,
                    &req.code,
                    wrap_header_lines(),
                ),
            )),
        }
    }

    fn run_loop(
        &self,
        wrapped: &str,
        current_gen: u64,
        deadline: Instant,
        ext_cancel: Option<&AtomicBool>,
    ) -> Result<Value, RunFailure> {
        let is_ext_cancelled = || ext_cancel.is_some_and(|c| c.load(Ordering::SeqCst));

        // Initial evaluation of the async IIFE wrapper.
        let eval_res = self.ctx.with(|ctx| -> Result<(), RunFailure> {
            let mut options = EvalOptions::default();
            options.filename = Some(located::script_file_for_gen(current_gen));
            match ctx.eval_with_options::<(), _>(wrapped, options) {
                Ok(()) => Ok(()),
                Err(_) => {
                    let thrown = thrown_from(ctx.catch());
                    if is_ext_cancelled() {
                        Err(RunFailure::Cancelled)
                    } else if self.is_timed_out_or_interrupted(deadline, &thrown.message) {
                        Err(RunFailure::Timeout)
                    } else {
                        Err(RunFailure::Thrown(thrown))
                    }
                }
            }
        });
        eval_res?;

        loop {
            // 1. Drain all pending QuickJS jobs.
            let drain_res = self.ctx.with(|ctx| -> Result<(), RunFailure> {
                match ctx.drain_jobs() {
                    Ok(()) => Ok(()),
                    Err(job_err) => {
                        let thrown = match job_err.into_value(&ctx) {
                            Ok(val) => thrown_from(val),
                            Err(e) => Thrown {
                                code: code::FAILED.to_string(),
                                message: format!("Script job error: {e}"),
                                stack: String::new(),
                            },
                        };
                        if is_ext_cancelled() {
                            Err(RunFailure::Cancelled)
                        } else if self.is_timed_out_or_interrupted(deadline, &thrown.message) {
                            Err(RunFailure::Timeout)
                        } else {
                            Err(RunFailure::Thrown(thrown))
                        }
                    }
                }
            });
            drain_res?;

            // 2. Check whether the async IIFE has settled.
            if let Some(settled) = check_run_done(&self.ctx)? {
                return match settled {
                    Ok(val) => Ok(val),
                    Err(thrown) => Err(RunFailure::Thrown(thrown)),
                };
            }

            // 3. Check cancellation and deadline.
            if is_ext_cancelled() {
                return Err(RunFailure::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline || self.cancelled.load(Ordering::Relaxed) {
                return Err(RunFailure::Timeout);
            }

            // 4. Fire any expired sleep timers.
            let expired = take_expired_timers(&self.state, now);
            if !expired.is_empty() {
                for id in expired {
                    call_orbit_resolve(&self.ctx, id, "null")?;
                }
                continue;
            }

            // 5. Sleep on completion channel until next timer or deadline.
            let next_wake = next_timer_instant(&self.state)
                .map(|t| t.min(deadline))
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
                    return Err(RunFailure::JsError(Error::new(
                        code::FAILED,
                        "Script completion channel closed unexpectedly.",
                    )));
                }
            }
        }
    }

    fn is_timed_out_or_interrupted(&self, deadline: Instant, msg: &str) -> bool {
        Instant::now() >= deadline
            || self.cancelled.load(Ordering::Relaxed)
            || msg.contains("interrupted")
    }
}

fn register_host_bindings(ctx: &Context, state: &Arc<Mutex<RunState>>) -> Result<(), Error> {
    ctx.with(|ctx| -> rquickjs::Result<()> {
        let globals = ctx.globals();

        // __orbit_start(id: u64, method: String, params_json: String)
        {
            let state = state.clone();
            let func = Function::new(
                ctx.clone(),
                move |id: u64, method: String, params_json: String| {
                    let (client, run_gen, deadline, cancel, tx) = {
                        let st = state.lock().unwrap_or_else(|p| p.into_inner());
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
                    let spawn_res =
                        thread::Builder::new()
                            .name("orbit-js-call".into())
                            .spawn(move || {
                                let outcome = match cancel {
                                    Some(ref flag) => {
                                        client.call_cancellable(&method, params, call_timeout, flag)
                                    }
                                    None => client.call(&method, params, call_timeout),
                                };
                                let _ = call_tx.send(Completion::Call {
                                    run_gen,
                                    id,
                                    outcome,
                                });
                            });
                    if let Err(e) = spawn_res {
                        let _ = tx.send(Completion::Call {
                            run_gen,
                            id,
                            outcome: Err(Error::new(
                                code::FAILED,
                                format!("Failed to spawn call thread: {e}"),
                            )),
                        });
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
            let msg = extract_caught_error(&ctx);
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

fn check_run_done(ctx: &Context) -> Result<Option<Result<Value, Thrown>>, RunFailure> {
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

fn parse_serialized_js_error(raw: &str) -> Thrown {
    let Ok(obj) = serde_json::from_str::<Value>(raw) else {
        return Thrown {
            code: code::FAILED.to_string(),
            message: raw.to_string(),
            stack: String::new(),
        };
    };
    let field = |name: &str| {
        obj.get(name)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Thrown {
        code: field("code").unwrap_or_else(|| code::FAILED.to_string()),
        message: field("message").unwrap_or_else(|| raw.to_string()),
        stack: field("stack").unwrap_or_default(),
    }
}

fn call_orbit_resolve(ctx: &Context, id: u64, json_str: &str) -> Result<(), RunFailure> {
    ctx.with(|ctx| {
        let func: Function = ctx.globals().get("__orbit_resolve").map_err(|e| {
            RunFailure::JsError(Error::new(
                code::FAILED,
                format!("Missing __orbit_resolve: {e}"),
            ))
        })?;
        match func.call::<_, ()>((id, json_str)) {
            Ok(()) => Ok(()),
            Err(_) => Err(RunFailure::JsError(Error::new(
                code::FAILED,
                extract_caught_error(&ctx),
            ))),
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
        let func: Function = ctx.globals().get("__orbit_reject").map_err(|e| {
            RunFailure::JsError(Error::new(
                code::FAILED,
                format!("Missing __orbit_reject: {e}"),
            ))
        })?;
        match func.call::<_, ()>((id, err_code, message)) {
            Ok(()) => Ok(()),
            Err(_) => Err(RunFailure::JsError(Error::new(
                code::FAILED,
                extract_caught_error(&ctx),
            ))),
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

fn extract_caught_error(ctx: &Ctx<'_>) -> String {
    thrown_from(ctx.catch()).message
}

/// Reads a thrown JS value: an exception's message and stack, or the value
/// itself as text.
fn thrown_from(val: JsValue<'_>) -> Thrown {
    let mut thrown = Thrown {
        code: code::FAILED.to_string(),
        message: String::new(),
        stack: String::new(),
    };
    if let Some(exc) = val.as_exception() {
        thrown.message = exc.message().unwrap_or_default();
        thrown.stack = exc.stack().unwrap_or_default();
        if thrown.message.is_empty() {
            thrown.message = thrown.stack.clone();
        }
        if !thrown.message.is_empty() {
            return thrown;
        }
    }
    thrown.message = match val.as_string().map(|s| s.to_string()) {
        Some(Ok(text)) => text,
        _ => format!("{val:?}"),
    };
    thrown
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
                    | "press" => Reply::ok(
                        req.id,
                        json!({
                            "method": req.method,
                            "params": req.params,
                        }),
                    ),
                    "wait" | "type" | "select" | "hover" | "cdp" | "cookies" | "pdf"
                    | "set_audio_muted" | "network" | "task" | "release" | "hand_off" => Reply::ok(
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
        assert_eq!(
            err.message,
            "undefinedThing is not defined (script line 1:1: undefinedThing.foo())"
        );

        let err = run("const n = 1;\nawait orbit.eval(n)");
        assert_eq!(
            err.message,
            "orbit.eval is not a function (script line 2:7: await orbit.eval(n))"
        );

        let err = run("const x =\n  2;\nfunction f() {\n  return missing.y;\n}\nf()");
        assert!(
            err.message
                .starts_with("missing is not defined (script line 4:"),
            "{}",
            err.message
        );

        let err = run("let ok = 1;\nfoo(;");
        assert!(err.message.contains("(script line 2:"), "{}", err.message);

        let err = run("throw new Error('boom')");
        assert!(
            err.message.starts_with("boom (script line 1:"),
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
}
