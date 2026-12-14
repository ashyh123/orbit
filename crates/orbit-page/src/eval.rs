//! JavaScript evaluation with cancellation and runaway-script termination.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::{
    session::{evict_if_same, is_session_dead_error, Transport},
    Page, Trouble, ANSWER,
};

/// Extra client-side wait past a user eval's `timeout_ms`, so Chromium's own
/// termination of a synchronous overrun answers first.
const USER_EVAL_GRACE: Duration = Duration::from_millis(500);
/// How long `stop_runaway_script` waits to see whether the page is idle.
const USER_EVAL_PROBE: Duration = Duration::from_millis(300);

pub(crate) enum EvalWaitOutcome {
    Completed(Result<Value, String>),
    Cancelled,
    TimedOut,
}

pub(crate) fn poll_cancellable_rx(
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
pub(crate) fn user_eval_params(expression: &str, timeout: Duration) -> Value {
    json!({
        "expression": expression,
        "awaitPromise": true,
        "returnByValue": true,
        "timeout": u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX).max(1),
    })
}

/// V8 answers this when evaluate's `timeout` (or `terminateExecution`)
/// stopped the script.
pub(crate) fn is_terminated_error(message: &str) -> bool {
    message.contains("Execution was terminated")
}

/// The DevTools transport's client-side deadline error (`"{method} timed out"`).
pub(crate) fn is_timeout_error(message: &str) -> bool {
    message.ends_with("timed out")
}

pub(crate) fn decide_stop_runaway_script(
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

pub(crate) fn eval_overrun_message(timeout: Duration, stopped: bool) -> String {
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

pub(crate) fn extract_eval_result(answer: Value) -> Result<Value, Trouble> {
    if let Some(thrown) = answer.get("exceptionDetails") {
        let why = thrown["exception"]["description"]
            .as_str()
            .or(thrown["text"].as_str())
            .unwrap_or("the page refused");
        return Err(Trouble::Failed(why.to_string()));
    }
    Ok(answer["result"]["value"].clone())
}

impl Page {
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
    pub(crate) fn stop_runaway_script(&self) -> bool {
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
}
