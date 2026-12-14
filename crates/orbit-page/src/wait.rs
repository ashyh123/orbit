//! Event-driven waits, load/navigation/URL waits, network idle, and watch conditions.

use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::{
    eval::{is_timeout_error, user_eval_params},
    events::{is_arrived, TabState, NETWORK_IDLE_QUIET},
    lock_mutex,
    session::is_session_dead_error,
    Page, SelectorState, Wait, WatchCondition, WatchHit,
};

pub(crate) fn is_cancelled(cancel: Option<&Arc<AtomicBool>>) -> bool {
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

pub(crate) fn selector_state_wait_js(
    selector_json: &str,
    state: SelectorState,
    chunk_ms: u64,
) -> String {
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

fn remaining_before(until: Instant) -> Option<Duration> {
    let rem = until.checked_duration_since(Instant::now())?;
    if rem.is_zero() {
        None
    } else {
        Some(rem)
    }
}

fn selector_state_str(state: SelectorState) -> &'static str {
    match state {
        SelectorState::Attached => "attached",
        SelectorState::Visible => "visible",
        SelectorState::Hidden => "hidden",
        SelectorState::Detached => "detached",
    }
}

pub(crate) fn dom_watch_spec(what: Wait, value: &str) -> Value {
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

pub(crate) fn build_dom_watch_spec(c: &WatchCondition) -> Result<Value, String> {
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

pub(crate) fn map_dom_watch_hit(
    dom_entries: &[(usize, &WatchCondition, Value)],
    matched: Value,
) -> WatchHit {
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

pub(crate) fn wait_network_watch(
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

impl Page {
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
    pub fn wait_for_loader_change(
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
        let mut st = lock_mutex(lock);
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
}
