//! Zero-GPUI-hop hot-path router for read-only and self-contained agent tools.
//!
//! Socket reader threads in [`super::server`] call [`FastRouter::try_dispatch`]
//! and [`FastRouter::try_cancel`] before falling back to the GPUI main thread.
//! Eligible calls (`snapshot`, `read`, `eval`, `wait`, `network` `list`/`body`/`apis`)
//! run on a persistent 4-thread worker pool using cached `DevToolsFfi`,
//! `RendererBridge`, and shared `TabRefs`, then reply directly on `Replies`.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, OnceLock, RwLock,
    },
    time::Instant,
};

use futures::channel::mpsc::UnboundedSender;
use gpui_cef::{devtools::DevToolsFfi, RendererBridge};
use orbit_agent::{
    protocol::{Error, Reply, Request},
    scope::Scope,
};
use serde_json::{json, Value};

use super::{
    audit, lock_mutex,
    page::Page,
    server::Replies,
    tools::{self, TabRefs},
    Live,
};

const WORKER_COUNT: usize = 4;

type FastJob = Box<dyn FnOnce() + Send + 'static>;

/// Per-tab cached handles needed to execute hot-path tools off the GPUI thread.
pub(crate) struct FastTabEntry {
    pub(crate) tab_id: u64,
    pub(crate) target_id: String,
    pub(crate) ffi: Option<Arc<DevToolsFfi>>,
    pub(crate) bridge: Option<Arc<RendererBridge>>,
    pub(crate) sleeping: Arc<AtomicBool>,
}

/// Per-connection state mirrored from [`super::Agent`] for lock-free/off-main dispatch.
pub(crate) struct FastConn {
    pub(crate) replies: Replies,
    pub(crate) live: RwLock<Live>,
    pub(crate) said_hello: Arc<AtomicBool>,
    pub(crate) paused: Arc<AtomicBool>,
    pub(crate) stopped: Arc<AtomicBool>,
    pub(crate) scope: RwLock<Scope>,
    pub(crate) agent_name: RwLock<Option<String>>,
    pub(crate) space_name: RwLock<Option<String>>,
    pub(crate) woke_pending: Arc<AtomicBool>,
    pub(crate) active_tab: AtomicU64,
    pub(crate) tabs: RwLock<HashMap<u64, Arc<FastTabEntry>>>,
    pub(crate) refs: Arc<Mutex<HashMap<u64, TabRefs>>>,
    pub(crate) in_flight_count: Arc<AtomicUsize>,
    pub(crate) in_flight_cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    pub(crate) slow_pending: Arc<AtomicUsize>,
    pub(crate) touch_pending: Arc<AtomicBool>,
    pub(crate) nonce: String,
}

impl FastConn {
    fn new(
        replies: Replies,
        live: Live,
        refs: Arc<Mutex<HashMap<u64, TabRefs>>>,
        slow_pending: Arc<AtomicUsize>,
        nonce: String,
    ) -> Self {
        Self {
            replies,
            live: RwLock::new(live),
            said_hello: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            stopped: Arc::new(AtomicBool::new(false)),
            scope: RwLock::new(Scope::default()),
            agent_name: RwLock::new(None),
            space_name: RwLock::new(None),
            woke_pending: Arc::new(AtomicBool::new(false)),
            active_tab: AtomicU64::new(0),
            tabs: RwLock::new(HashMap::new()),
            refs,
            in_flight_count: Arc::new(AtomicUsize::new(0)),
            in_flight_cancels: Mutex::new(HashMap::new()),
            slow_pending,
            touch_pending: Arc::new(AtomicBool::new(false)),
            nonce,
        }
    }

    fn cancel_all_in_flight(&self) {
        let mut cancels = lock_mutex(&self.in_flight_cancels);
        for (_, flag) in cancels.drain() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

/// RAII guard that tracks an active fast-path request in `in_flight_count` and
/// `in_flight_cancels`, ensuring cleanup even on early return or panic.
struct InFlightGuard {
    conn: Arc<FastConn>,
    request_id: u64,
}

impl InFlightGuard {
    fn enter(conn: Arc<FastConn>, request_id: u64, cancel: Arc<AtomicBool>) -> Self {
        conn.in_flight_count.fetch_add(1, Ordering::AcqRel);
        lock_mutex(&conn.in_flight_cancels).insert(request_id, cancel);
        Self { conn, request_id }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        lock_mutex(&self.conn.in_flight_cancels).remove(&self.request_id);
        self.conn.in_flight_count.fetch_sub(1, Ordering::AcqRel);
    }
}

/// RAII guard that releases an in-flight slow-path request count when the slow
/// request completes, fails, or is dropped.
pub(crate) struct SlowPendingGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for SlowPendingGuard {
    fn drop(&mut self) {
        saturating_dec(&self.counter);
    }
}

/// RAII guard that reserves one of the [`WORKER_COUNT`] fast-router worker
/// slots, preventing long hot-path calls from starving the shared pool.
struct BusyWorkerGuard {
    busy_workers: Arc<AtomicUsize>,
}

impl Drop for BusyWorkerGuard {
    fn drop(&mut self) {
        self.busy_workers.fetch_sub(1, Ordering::AcqRel);
    }
}

fn saturating_dec(counter: &AtomicUsize) {
    let _ = counter.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
        Some(v.saturating_sub(1))
    });
}

/// Lazy worker pool and connection table for zero-GPUI-hop tool dispatch.
pub(crate) struct FastRouter {
    pool: OnceLock<Mutex<mpsc::Sender<FastJob>>>,
    busy_workers: Arc<AtomicUsize>,
    conns: RwLock<HashMap<u64, Arc<FastConn>>>,
    slow_pending: Mutex<HashMap<u64, Arc<AtomicUsize>>>,
    touch_tx: Option<UnboundedSender<u64>>,
}

impl FastRouter {
    /// Creates a `FastRouter` whose 4-thread worker pool is spawned lazily on first dispatch.
    pub(crate) fn new(touch_tx: Option<UnboundedSender<u64>>) -> Arc<Self> {
        Arc::new(Self {
            pool: OnceLock::new(),
            busy_workers: Arc::new(AtomicUsize::new(0)),
            conns: RwLock::new(HashMap::new()),
            slow_pending: Mutex::new(HashMap::new()),
            touch_tx,
        })
    }

    fn try_reserve_worker(&self) -> Option<BusyWorkerGuard> {
        self.busy_workers
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |busy| {
                (busy < WORKER_COUNT).then_some(busy + 1)
            })
            .ok()
            .map(|_| BusyWorkerGuard {
                busy_workers: Arc::clone(&self.busy_workers),
            })
    }

    fn slow_counter(&self, connection: u64) -> Arc<AtomicUsize> {
        let mut map = lock_mutex(&self.slow_pending);
        Arc::clone(
            map.entry(connection)
                .or_insert_with(|| Arc::new(AtomicUsize::new(0))),
        )
    }

    /// Marks one slow-path request as queued/in-flight for `connection` so
    /// subsequent hot-path requests on the same connection cannot overtake it.
    pub(crate) fn begin_slow_request(&self, connection: u64) {
        self.slow_counter(connection).fetch_add(1, Ordering::AcqRel);
    }

    /// Releases one slow-path request for `connection` (used on early drop/error
    /// paths where no [`SlowPendingGuard`] was taken).
    pub(crate) fn end_slow_request(&self, connection: u64) {
        let counter = lock_mutex(&self.slow_pending).get(&connection).cloned();
        if let Some(counter) = counter {
            saturating_dec(&counter);
        }
    }

    /// Takes an RAII guard that decrements `connection`'s `slow_pending` count
    /// when dropped.
    pub(crate) fn take_slow_guard(&self, connection: u64) -> Option<SlowPendingGuard> {
        lock_mutex(&self.slow_pending)
            .get(&connection)
            .cloned()
            .map(|counter| SlowPendingGuard { counter })
    }

    fn sender(&self) -> &Mutex<mpsc::Sender<FastJob>> {
        self.pool.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<FastJob>();
            let rx = Arc::new(Mutex::new(rx));
            for idx in 0..WORKER_COUNT {
                let rx = Arc::clone(&rx);
                let _ = std::thread::Builder::new()
                    .name(format!("agent-fast-{idx}"))
                    .spawn(move || loop {
                        let job = {
                            let guard = lock_mutex(&rx);
                            guard.recv()
                        };
                        match job {
                            Ok(job) => job(),
                            Err(_) => return,
                        }
                    });
            }
            Mutex::new(tx)
        })
    }

    pub(crate) fn register_conn(
        &self,
        connection: u64,
        replies: Replies,
        live: Live,
        refs: Arc<Mutex<HashMap<u64, TabRefs>>>,
        nonce: String,
    ) {
        let slow_pending = self.slow_counter(connection);
        let conn = Arc::new(FastConn::new(replies, live, refs, slow_pending, nonce));
        write_rwlock(&self.conns).insert(connection, conn);
    }

    pub(crate) fn remove_conn(&self, connection: u64) {
        lock_mutex(&self.slow_pending).remove(&connection);
        if let Some(conn) = write_rwlock(&self.conns).remove(&connection) {
            conn.stopped.store(true, Ordering::Release);
            conn.cancel_all_in_flight();
        }
    }

    pub(crate) fn clear_all(&self) {
        lock_mutex(&self.slow_pending).clear();
        let drained: Vec<Arc<FastConn>> = {
            let mut conns = write_rwlock(&self.conns);
            conns.drain().map(|(_, c)| c).collect()
        };
        for conn in drained {
            conn.stopped.store(true, Ordering::Release);
            conn.cancel_all_in_flight();
        }
    }

    pub(crate) fn set_hello(&self, connection: u64, name: String) {
        if let Some(conn) = self.conn(connection) {
            *write_rwlock(&conn.agent_name) = Some(name);
            conn.said_hello.store(true, Ordering::Release);
        }
    }

    pub(crate) fn set_paused(&self, connection: u64, paused: bool) {
        if let Some(conn) = self.conn(connection) {
            conn.paused.store(paused, Ordering::Release);
        }
    }

    pub(crate) fn set_stopped(&self, connection: u64, stopped: bool) {
        if let Some(conn) = self.conn(connection) {
            conn.stopped.store(stopped, Ordering::Release);
            if stopped {
                conn.cancel_all_in_flight();
            }
        }
    }

    pub(crate) fn set_scope(&self, connection: u64, scope: Scope) {
        if let Some(conn) = self.conn(connection) {
            *write_rwlock(&conn.scope) = scope;
        }
    }

    pub(crate) fn set_space_name(&self, connection: u64, space_name: Option<String>) {
        if let Some(conn) = self.conn(connection) {
            *write_rwlock(&conn.space_name) = space_name;
        }
    }

    pub(crate) fn set_woke_pending(&self, connection: u64, pending: bool) {
        if let Some(conn) = self.conn(connection) {
            conn.woke_pending.store(pending, Ordering::Release);
        }
    }

    pub(crate) fn set_live(&self, connection: u64, live: Live) {
        if let Some(conn) = self.conn(connection) {
            *write_rwlock(&conn.live) = live;
        }
    }

    pub(crate) fn set_active_tab(&self, connection: u64, tab: u64) {
        if let Some(conn) = self.conn(connection) {
            conn.active_tab.store(tab, Ordering::Release);
        }
    }

    pub(crate) fn upsert_tab(
        &self,
        connection: u64,
        tab_id: u64,
        target_id: String,
        ffi: Arc<DevToolsFfi>,
        bridge: Arc<RendererBridge>,
    ) {
        if let Some(conn) = self.conn(connection) {
            let entry = Arc::new(FastTabEntry {
                tab_id,
                target_id,
                ffi: Some(ffi),
                bridge: Some(bridge),
                sleeping: Arc::new(AtomicBool::new(false)),
            });
            write_rwlock(&conn.tabs).insert(tab_id, entry);
        }
    }

    pub(crate) fn remove_tab(&self, connection: u64, tab_id: u64) {
        if let Some(conn) = self.conn(connection) {
            write_rwlock(&conn.tabs).remove(&tab_id);
            if conn.active_tab.load(Ordering::Acquire) == tab_id {
                conn.active_tab.store(0, Ordering::Release);
            }
        }
    }

    pub(crate) fn clear_tabs(&self, connection: u64) {
        if let Some(conn) = self.conn(connection) {
            write_rwlock(&conn.tabs).clear();
            conn.active_tab.store(0, Ordering::Release);
        }
    }

    pub(crate) fn has_in_flight(&self, connection: u64) -> bool {
        self.conn(connection)
            .is_some_and(|conn| conn.in_flight_count.load(Ordering::Acquire) > 0)
    }

    pub(crate) fn clear_touch_pending(&self, connection: u64) {
        if let Some(conn) = self.conn(connection) {
            conn.touch_pending.store(false, Ordering::Release);
        }
    }

    fn conn(&self, connection: u64) -> Option<Arc<FastConn>> {
        read_rwlock(&self.conns).get(&connection).cloned()
    }

    /// Intercepts `cancel` requests for in-flight fast-path calls. Returns `true`
    /// if handled directly; `false` if the request should fall through to GPUI.
    pub(crate) fn try_cancel(&self, connection: u64, request: &Request) -> bool {
        if request.method != "cancel" {
            return false;
        }
        let Some(req_id) = request.params.get("id").and_then(Value::as_u64) else {
            return false;
        };
        let Some(conn) = self.conn(connection) else {
            return false;
        };
        let found = {
            let cancels = lock_mutex(&conn.in_flight_cancels);
            cancels.get(&req_id).cloned()
        };
        let Some(flag) = found else {
            return false;
        };
        flag.store(true, Ordering::SeqCst);
        let _ = conn
            .replies
            .send(Reply::ok(request.id, json!({ "cancelled": true })).to_line());
        true
    }

    /// Attempts to dispatch an eligible hot-path tool call off the GPUI main thread.
    /// Returns `true` if handled (either answered immediately or enqueued on the
    /// worker pool); `false` if it must fall back to the GPUI main thread.
    pub(crate) fn try_dispatch(&self, connection: u64, request: &Request) -> bool {
        if !is_hot_path_request(&request.method, &request.params) {
            return false;
        }
        let Some(conn) = self.conn(connection) else {
            return false;
        };
        if !conn.said_hello.load(Ordering::Acquire)
            || conn.paused.load(Ordering::Acquire)
            || conn.stopped.load(Ordering::Acquire)
            || conn.woke_pending.load(Ordering::Acquire)
            || conn.slow_pending.load(Ordering::Acquire) > 0
        {
            return false;
        }

        let tab_id = match tools::named_tab(&request.params) {
            Ok(Some(tab)) => tab,
            Ok(None) => conn.active_tab.load(Ordering::Acquire),
            Err(_) => return false,
        };
        if tab_id == 0 {
            return false;
        }

        let entry = {
            let tabs = read_rwlock(&conn.tabs);
            tabs.get(&tab_id).cloned()
        };
        let Some(entry) = entry else {
            return false;
        };
        if entry.sleeping.load(Ordering::Acquire)
            || entry.ffi.as_ref().is_some_and(|ffi| !ffi.is_alive())
        {
            return false;
        }
        if tools::is_tab_auth_sealed(entry.tab_id) {
            self.send_immediate_error(
                connection,
                &conn,
                request,
                Error::new(
                    orbit_agent::protocol::code::REFUSED,
                    "Tab is temporarily sealed during a credential fill transaction.",
                ),
            );
            return true;
        }
        if Page::cached_pending_dialog(&entry.target_id).is_some() {
            return false;
        }

        let scope = read_rwlock(&conn.scope).clone();
        if !scope.is_unrestricted() {
            if let Err(err) = scope.check_call(&request.method, &request.params) {
                self.send_immediate_error(connection, &conn, request, err);
                return true;
            }
            if scope.allowed_domains.is_some() {
                let Ok(page) = Page::attach_with_ffi(&entry.target_id, entry.ffi.clone()) else {
                    return false;
                };
                let Some(url) = page.cached_main_url() else {
                    return false;
                };
                if let Err(err) = scope.check_page(&url) {
                    self.send_immediate_error(connection, &conn, request, err);
                    return true;
                }
            }
        }

        let settings = crate::settings::current();
        if settings.agent_security_mode != crate::settings::AgentSecurityMode::Unrestricted {
            let page_url = Page::attach_with_ffi(&entry.target_id, entry.ffi.clone())
                .ok()
                .and_then(|p| p.cached_main_url());
            match crate::agent::policy::evaluate_tool_call(
                &settings.agent_policy(),
                &request.method,
                &request.params,
                page_url.as_deref(),
            ) {
                crate::agent::policy::PolicyDecision::Allow => {}
                crate::agent::policy::PolicyDecision::Deny { message, .. } => {
                    self.send_immediate_error(
                        connection,
                        &conn,
                        request,
                        Error::new(orbit_agent::protocol::code::REFUSED, message),
                    );
                    return true;
                }
                crate::agent::policy::PolicyDecision::Confirm { .. } => {
                    return false;
                }
            }
        }
        let Some(worker_guard) = self.try_reserve_worker() else {
            return false;
        };

        self.notify_touch_call(connection, &conn);

        let cancel = Arc::new(AtomicBool::new(false));
        let live = read_rwlock(&conn.live).with_cancel(Arc::clone(&cancel));
        let guard = InFlightGuard::enter(Arc::clone(&conn), request.id, cancel);
        let method = request.method.clone();
        let params = request.params.clone();
        let req_id = request.id;

        let job: FastJob = Box::new(move || {
            let _worker_guard = worker_guard;
            let _guard = guard;
            let began = Instant::now();
            let mut outcome = execute_hot_path(&_guard.conn.refs, &entry, &live, &method, &params);
            let mode = crate::settings::current().agent_security_mode;
            if mode != crate::settings::AgentSecurityMode::Unrestricted {
                if let Ok(ref mut val) = outcome {
                    sanitize_hot_path_result(&method, val, mode, &_guard.conn.nonce);
                }
            }
            write_audit_off_main(connection, &_guard.conn, &method, &params, &outcome, began);
            let replies = _guard.conn.replies.clone();
            drop(_guard);
            drop(_worker_guard);
            let _ = replies.send(
                Reply {
                    id: req_id,
                    outcome,
                }
                .to_line(),
            );
        });

        let send_res = lock_mutex(self.sender()).send(job);
        if send_res.is_err() {
            return false;
        }
        true
    }

    fn send_immediate_error(
        &self,
        connection: u64,
        conn: &Arc<FastConn>,
        request: &Request,
        err: Error,
    ) {
        self.notify_touch_call(connection, conn);
        let outcome: Result<Value, Error> = Err(err);
        write_audit_off_main(
            connection,
            conn,
            &request.method,
            &request.params,
            &outcome,
            Instant::now(),
        );
        let _ = conn.replies.send(
            Reply {
                id: request.id,
                outcome,
            }
            .to_line(),
        );
    }

    fn notify_touch_call(&self, connection: u64, conn: &Arc<FastConn>) {
        if conn
            .touch_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            if let Some(ref touch_tx) = self.touch_tx {
                let _ = touch_tx.unbounded_send(connection);
            }
        }
    }
}

fn is_hot_path_request(method: &str, params: &Value) -> bool {
    match method {
        "snapshot" | "read" | "eval" | "wait" => true,
        "network" => matches!(
            params.get("action").and_then(Value::as_str),
            None | Some("list" | "body" | "apis")
        ),
        _ => false,
    }
}

fn execute_hot_path(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    entry: &FastTabEntry,
    live: &Live,
    method: &str,
    params: &Value,
) -> Result<Value, Error> {
    live.check()?;
    let Some(ref bridge) = entry.bridge else {
        return Err(tools::failed(
            "Missing renderer bridge for fast-path tab.".to_string(),
        ));
    };
    match method {
        "snapshot" => tools::run_snapshot_with_refs(
            refs,
            entry.tab_id,
            &entry.target_id,
            entry.ffi.clone(),
            Arc::clone(bridge),
            live,
            params,
        ),
        "read" => tools::run_read_blocking(entry.tab_id, &entry.target_id, entry.ffi.clone(), live),
        "eval" => {
            tools::run_eval_blocking(&entry.target_id, entry.ffi.clone(), bridge, live, params)
        }
        "wait" => {
            tools::run_wait_blocking(&entry.target_id, entry.ffi.clone(), bridge, live, params)
        }
        "network" => tools::run_network_list_or_body_blocking(
            &entry.target_id,
            entry.ffi.clone(),
            live,
            params,
        ),
        _ => Err(tools::failed(format!(
            "Unsupported fast-path method: {method}"
        ))),
    }
}

fn write_audit_off_main(
    connection: u64,
    conn: &FastConn,
    tool: &str,
    params: &Value,
    outcome: &Result<Value, Error>,
    began: Instant,
) {
    let Some(path) = audit::log_path() else {
        return;
    };
    let agent = read_rwlock(&conn.agent_name).clone();
    let space = read_rwlock(&conn.space_name).clone();
    audit::record_entry(
        Some(path),
        connection,
        agent,
        tool.to_string(),
        space,
        outcome.is_ok(),
        outcome.as_ref().err().map(|e| e.code.to_string()),
        u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        params,
    );
}

fn sanitize_hot_path_result(
    method: &str,
    val: &mut Value,
    mode: crate::settings::AgentSecurityMode,
    nonce: &str,
) {
    match method {
        "read" | "snapshot" => {
            if let Some(text) = val.get("text").and_then(Value::as_str) {
                val["text"] = Value::String(crate::agent::sanitizer::sanitize_page_output(
                    text, mode, nonce, true,
                ));
            }
        }
        "network" => {
            for field in ["body", "text"] {
                if let Some(text) = val.get(field).and_then(Value::as_str) {
                    val[field] = Value::String(crate::agent::sanitizer::sanitize_page_output(
                        text, mode, nonce, false,
                    ));
                }
            }
        }
        _ => {}
    }
}

impl crate::agent::server::FastDispatch for FastRouter {
    fn try_cancel(&self, connection: u64, request: &Request) -> bool {
        FastRouter::try_cancel(self, connection, request)
    }

    fn try_dispatch(&self, connection: u64, request: &Request) -> bool {
        FastRouter::try_dispatch(self, connection, request)
    }

    fn begin_slow_request(&self, connection: u64) {
        FastRouter::begin_slow_request(self, connection);
    }

    fn end_slow_request(&self, connection: u64) {
        FastRouter::end_slow_request(self, connection);
    }
}

fn read_rwlock<T>(rw: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write_rwlock<T>(rw: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    rw.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orbit_agent::protocol::code;
    use std::time::Duration;

    fn test_router_with_conn(
        connection: u64,
    ) -> (Arc<FastRouter>, mpsc::Receiver<String>, Arc<FastTabEntry>) {
        let router = FastRouter::new(None);
        let (tx, rx) = mpsc::channel::<String>();
        let refs = Arc::new(Mutex::new(HashMap::new()));
        router.register_conn(
            connection,
            tx,
            Live::new(),
            refs,
            crate::agent::sanitizer::generate_nonce(),
        );
        router.set_hello(connection, "test-agent".to_string());
        router.set_active_tab(connection, 1);

        let entry = Arc::new(FastTabEntry {
            tab_id: 1,
            target_id: "target-1".to_string(),
            ffi: None,
            bridge: None,
            sleeping: Arc::new(AtomicBool::new(false)),
        });
        write_rwlock(&router.conn(connection).unwrap().tabs).insert(1, Arc::clone(&entry));
        (router, rx, entry)
    }

    fn req(id: u64, method: &str, params: Value) -> Request {
        Request {
            id,
            method: method.to_string(),
            params,
        }
    }

    #[test]
    fn read_only_scope_refuses_mutating_eval_on_fast_path() {
        let (router, rx, _entry) = test_router_with_conn(1);
        router.set_scope(
            1,
            Scope {
                allowed_domains: None,
                read_only: true,
            },
        );
        let handled = router.try_dispatch(1, &req(10, "eval", json!({ "expression": "1+1" })));
        assert!(handled, "read_only refusal should be handled by FastRouter");
        let line = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let reply = Reply::from_line(&line).unwrap();
        assert_eq!(reply.id, 10);
        assert_eq!(reply.outcome.unwrap_err().code, code::REFUSED);
    }

    #[test]
    fn falls_back_when_paused_stopped_sleeping_or_woke_pending() {
        let (router, _rx, entry) = test_router_with_conn(2);
        let snap = req(1, "snapshot", json!({}));

        router.set_paused(2, true);
        assert!(!router.try_dispatch(2, &snap));
        router.set_paused(2, false);

        router.set_stopped(2, true);
        assert!(!router.try_dispatch(2, &snap));
        router.set_stopped(2, false);

        router.set_woke_pending(2, true);
        assert!(!router.try_dispatch(2, &snap));
        router.set_woke_pending(2, false);

        entry.sleeping.store(true, Ordering::Release);
        assert!(!router.try_dispatch(2, &snap));
        entry.sleeping.store(false, Ordering::Release);

        // Non-hot-path tools always fall back.
        assert!(!router.try_dispatch(2, &req(2, "click", json!({ "ref": "e1" }))));
        assert!(!router.try_dispatch(2, &req(3, "network", json!({ "action": "har" }))));
    }

    #[test]
    fn in_flight_raii_tracking_cleans_up_on_drop() {
        let (router, _rx, _entry) = test_router_with_conn(3);
        let conn = router.conn(3).unwrap();
        assert!(!router.has_in_flight(3));
        {
            let cancel = Arc::new(AtomicBool::new(false));
            let _guard = InFlightGuard::enter(Arc::clone(&conn), 42, cancel);
            assert!(router.has_in_flight(3));
            assert!(conn.in_flight_cancels.lock().unwrap().contains_key(&42));
        }
        assert!(!router.has_in_flight(3));
        assert!(!conn.in_flight_cancels.lock().unwrap().contains_key(&42));
    }

    #[test]
    fn cancel_flag_propagates_to_in_flight_fast_request() {
        let (router, rx, _entry) = test_router_with_conn(4);
        let conn = router.conn(4).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let _guard = InFlightGuard::enter(Arc::clone(&conn), 99, Arc::clone(&cancel));

        assert!(!cancel.load(Ordering::SeqCst));
        let handled = router.try_cancel(4, &req(100, "cancel", json!({ "id": 99 })));
        assert!(handled);
        assert!(cancel.load(Ordering::SeqCst));

        let line = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let reply = Reply::from_line(&line).unwrap();
        assert_eq!(reply.id, 100);
        assert_eq!(reply.outcome.unwrap(), json!({ "cancelled": true }));

        // Unknown request id falls through to GPUI.
        assert!(!router.try_cancel(4, &req(101, "cancel", json!({ "id": 999 }))));
    }

    #[test]
    fn set_live_replaces_ended_live_token() {
        let (router, _rx, _entry) = test_router_with_conn(5);
        let old_live = Live::new();
        router.set_live(5, old_live.clone());
        assert!(read_rwlock(&router.conn(5).unwrap().live).check().is_ok());

        // Simulate release/take_over ending old Live and installing a fresh one.
        drop(old_live);
        let new_live = Live::new();
        router.set_live(5, new_live);
        assert!(read_rwlock(&router.conn(5).unwrap().live).check().is_ok());
    }

    #[test]
    fn hot_path_allows_network_apis_and_wait_watch() {
        assert!(is_hot_path_request(
            "network",
            &json!({ "action": "apis", "filter": "/api" })
        ));
        assert!(is_hot_path_request(
            "wait",
            &json!({ "for": "watch", "conditions": [{ "kind": "network", "value": "/api" }] })
        ));
        assert!(!is_hot_path_request("network", &json!({ "action": "har" })));
    }

    #[test]
    fn fast_router_starts_without_spawning_workers() {
        let router = FastRouter::new(None);
        assert!(router.pool.get().is_none());
    }

    #[test]
    fn fast_router_spawns_workers_lazily_on_first_job() {
        let router = FastRouter::new(None);
        assert!(router.pool.get().is_none());

        let (done_tx, done_rx) = mpsc::channel();
        lock_mutex(router.sender())
            .send(Box::new(move || {
                let name = std::thread::current()
                    .name()
                    .unwrap_or_default()
                    .to_string();
                let _ = done_tx.send(name);
            }))
            .unwrap();

        assert!(router.pool.get().is_some());
        let thread_name = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            thread_name.starts_with("agent-fast-"),
            "expected agent-fast-* thread, got {thread_name}"
        );
    }

    #[test]
    fn try_dispatch_falls_back_when_all_workers_are_busy() {
        let (router, rx, _entry) = test_router_with_conn(6);
        let snap = req(20, "snapshot", json!({}));

        let mut guards = Vec::new();
        for _ in 0..WORKER_COUNT {
            guards.push(
                router
                    .try_reserve_worker()
                    .expect("worker slot should be available"),
            );
        }
        assert!(router.try_reserve_worker().is_none());
        assert!(
            !router.try_dispatch(6, &snap),
            "full worker pool must fall back to slow path instead of queuing"
        );

        // Releasing one slot allows dispatch again.
        guards.pop();
        assert!(router.try_dispatch(6, &snap));
        let line = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let reply = Reply::from_line(&line).unwrap();
        assert_eq!(reply.id, 20);
        // Once the fast job completes, its worker slot is returned.
        drop(guards);
        assert_eq!(router.busy_workers.load(Ordering::Acquire), 0);
    }

    #[test]
    fn slow_pending_barrier_blocks_fast_dispatch_until_guard_drops() {
        let (router, rx, _entry) = test_router_with_conn(7);
        let snap = req(30, "snapshot", json!({}));

        router.begin_slow_request(7);
        assert!(
            !router.try_dispatch(7, &snap),
            "hot-path call must not overtake queued slow request"
        );

        let guard = router
            .take_slow_guard(7)
            .expect("slow_pending guard should exist");
        assert!(!router.try_dispatch(7, &snap));

        drop(guard);
        assert!(
            router.try_dispatch(7, &snap),
            "fast dispatch should resume once slow_pending drains to 0"
        );
        let line = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let reply = Reply::from_line(&line).unwrap();
        assert_eq!(reply.id, 30);
    }

    #[test]
    fn slow_pending_tracks_requests_queued_before_register_conn() {
        let router = FastRouter::new(None);
        router.begin_slow_request(8);
        let (tx, _rx) = mpsc::channel::<String>();
        router.register_conn(
            8,
            tx,
            Live::new(),
            Arc::new(Mutex::new(HashMap::new())),
            crate::agent::sanitizer::generate_nonce(),
        );
        router.set_hello(8, "test-agent".to_string());
        router.set_active_tab(8, 1);
        let entry = Arc::new(FastTabEntry {
            tab_id: 1,
            target_id: "target-8".to_string(),
            ffi: None,
            bridge: None,
            sleeping: Arc::new(AtomicBool::new(false)),
        });
        write_rwlock(&router.conn(8).unwrap().tabs).insert(1, entry);

        // Pre-registered slow request still blocks fast dispatch until drained.
        assert!(!router.try_dispatch(8, &req(31, "snapshot", json!({}))));
        router.end_slow_request(8);
        assert_eq!(
            router.conn(8).unwrap().slow_pending.load(Ordering::Acquire),
            0
        );
        // Extra end_slow_request never underflows.
        router.end_slow_request(8);
        assert_eq!(
            router.conn(8).unwrap().slow_pending.load(Ordering::Acquire),
            0
        );
    }

    #[test]
    fn register_conn_preserves_exact_passed_nonce() {
        let router = FastRouter::new(None);
        let (tx, _rx) = mpsc::channel::<String>();
        let expected = crate::agent::sanitizer::generate_nonce();
        assert_eq!(expected.len(), 16);
        assert!(expected
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        router.register_conn(
            9,
            tx,
            Live::new(),
            Arc::new(Mutex::new(HashMap::new())),
            expected.clone(),
        );
        assert_eq!(router.conn(9).unwrap().nonce, expected);
    }
}
