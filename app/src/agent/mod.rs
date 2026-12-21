//! Agents outside Orbit, such as Claude Code, using the browser.
//!
//! Orbit has no AI in it. With Settings › Experimental › Let agents use
//! Orbit on, it listens on a socket in its profile folder, and an agent reaches it
//! through `orbit mcp` (the `orbit-agent` crate). Each connection is one
//! agent. See `docs/agents.md` for the whole design.
//!
//! - [`server`]: the socket's threads.
//! - [`snapshot`]: a page as an agent reads it.
//!
//! - [`tools`]: what each tool does, in the agent's own window
//!   (`browser/agent.rs`).
//! - [`page`]: reading a page and acting in it, over DevTools.
//!
//! What is built so far: the socket, the agent's window, the tools that work
//! in it, going into those of the person's spaces they have opened to agents,
//! and taking over the person's own windows via `take_over`.

pub use orbit_agent_core::input::replies;
pub use orbit_agent_core::input::scroll_settle;
pub use orbit_agent_core::{policy, sanitizer, server, snapshot};
pub mod audit;
pub(crate) mod fast_router;
mod native_tools;
pub use orbit_page as page;
pub mod pinned_context;
pub mod tools;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
};

use futures::{channel::mpsc, StreamExt};
use gpui::{App, Global, WindowHandle};
use orbit_agent::{
    protocol::{self, code, Error, Reply, Request, PROTOCOL},
    scope::Scope,
};
use serde_json::{json, Value};

use self::server::{Inbound, Replies, Serving};
use crate::browser::Keep;

/// One agent, for as long as its connection lasts.
struct Agent {
    replies: Replies,
    /// Who it says it is, once it has said hello. Its own word, so shown,
    /// never trusted.
    name: Option<String>,
    /// Its host window, once it has opened something or claimed a space.
    window: Option<WindowHandle<crate::browser::BrowserWindow>>,
    /// The Space ID inside `window` controlled by this agent (either a task
    /// space created by `open`, or a user space claimed via `take_over`).
    /// `None` only for a fallback standalone agent window.
    space_id: Option<u64>,
    /// Whether `space_id` is an existing user space attached via `take_over`,
    /// rather than a task-created space or fallback standalone window.
    claimed_user_space: bool,
    /// Persistent task ID if this agent is attached to a registered task space.
    task_id: Option<String>,
    /// Space ID most recently delivered by `release` without being destroyed.
    last_delivered_space_id: Option<u64>,
    /// The refs of its latest snapshot of each tab (shared with [`fast_router::FastConn`]).
    refs: Arc<Mutex<HashMap<u64, tools::TabRefs>>>,
    /// The person closed its space or window, which stops it for good.
    stopped: bool,
    /// Ends when the agent goes, or is sent out of a space, so that what its
    /// calls still had on the way is not done.
    live: Live,
    /// The guardrails it declared with `open`: once set, they hold for as
    /// long as it is connected, whichever workspace it is in.
    scope: Scope,
    /// Tabs a call of its found asleep and so loaded afresh, to be told once,
    /// in the next result (`receipt.woke_from_sleep`).
    woke: Vec<u64>,
    /// OS peer process ID resolved from the Unix domain socket at connect time.
    pub(crate) peer_pid: Option<u32>,
    /// OS peer executable path resolved from the Unix domain socket at connect time.
    pub(crate) peer_exe_path: Option<String>,
    /// Per-connection 16-char lowercase hex nonce generated at connect time.
    pub(crate) nonce: String,
}

impl Drop for Agent {
    // Gone from the list, as when it disconnects or agents are turned off:
    // nothing it asked for is done after this.
    fn drop(&mut self) {
        self.live.end();
    }
}

/// Whether what an agent's call set going may still be done. A call holds
/// the one its agent had when it started, and looks at it right before it
/// does anything to a page, after any wait: it ends when the agent goes,
/// when agents are turned off, when its window is sent out of a space, or
/// when the specific request is cancelled via `cancel`.
#[derive(Clone)]
pub(crate) struct Live {
    alive: Arc<AtomicBool>,
    cancel: Option<Arc<AtomicBool>>,
}

impl Live {
    pub(crate) fn new() -> Self {
        Self {
            alive: Arc::new(AtomicBool::new(true)),
            cancel: None,
        }
    }

    fn end(&self) {
        self.alive.store(false, Ordering::SeqCst);
    }

    pub(crate) fn with_cancel(&self, cancel: Arc<AtomicBool>) -> Self {
        Self {
            alive: Arc::clone(&self.alive),
            cancel: Some(cancel),
        }
    }

    pub(crate) fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
        self.cancel.clone()
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            return Err(Error::new(code::REFUSED, "Cancelled."));
        }
        match self.alive.load(Ordering::SeqCst) {
            true => Ok(()),
            false => Err(Error::new(
                code::REFUSED,
                "That was not done: while it was on its way, the person turned agents off or \
                 changed which spaces you may use. Call `spaces` to see where you are now.",
            )),
        }
    }
}

/// Lifecycle state of a persistent agent task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskState {
    Active,
    Detached,
    HandedOff,
}

impl TaskState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Detached => "detached",
            Self::HandedOff => "handed_off",
        }
    }
}

/// Metadata for a persistent agent task space that survives client disconnects.
#[derive(Clone)]
pub(crate) struct PersistentTask<W = WindowHandle<crate::browser::BrowserWindow>> {
    pub(crate) task_id: String,
    pub(crate) label: String,
    pub(crate) window: W,
    pub(crate) space_id: u64,
    pub(crate) state: TaskState,
    pub(crate) owner_connection: Option<u64>,
    pub(crate) hand_off_reason: Option<String>,
    /// The guardrails of the agent that made it: whoever claims it next is
    /// held to them too.
    pub(crate) scope: Scope,
}

/// Acquires a mutex guard, recovering the inner value if poisoned.
pub(crate) fn lock_mutex<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Registry of persistent agent tasks keyed by `task_id`.
pub(crate) struct TaskRegistry<W = WindowHandle<crate::browser::BrowserWindow>> {
    tasks: HashMap<String, PersistentTask<W>>,
}

impl<W> Default for TaskRegistry<W> {
    fn default() -> Self {
        Self {
            tasks: HashMap::new(),
        }
    }
}

impl<W> std::ops::Deref for TaskRegistry<W> {
    type Target = HashMap<String, PersistentTask<W>>;
    fn deref(&self) -> &Self::Target {
        &self.tasks
    }
}

impl<W> std::ops::DerefMut for TaskRegistry<W> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tasks
    }
}

impl<W> TaskRegistry<W> {
    pub(crate) fn insert(&mut self, task: PersistentTask<W>) -> Option<PersistentTask<W>> {
        self.tasks.insert(task.task_id.clone(), task)
    }

    pub(crate) fn contains(&self, task_id: &str) -> bool {
        self.tasks.contains_key(task_id)
    }

    /// Removes every persistent task referencing `space_id`, returning how many
    /// were pruned.
    pub(crate) fn prune_space(&mut self, space_id: u64) -> usize {
        let before = self.tasks.len();
        self.tasks.retain(|_, task| task.space_id != space_id);
        before - self.tasks.len()
    }
}

struct Agents {
    serving: Option<Serving>,
    agents: HashMap<u64, Agent>,
    inbound: mpsc::UnboundedSender<Inbound>,
    in_flight: HashMap<(u64, u64), Arc<AtomicBool>>,
    tasks: TaskRegistry,
    fast_router: Arc<fast_router::FastRouter>,
}

impl Global for Agents {}

/// Starts listening if agents are on. Once, at launch.
pub fn init(cx: &mut App) {
    let (inbound, mut received) = mpsc::unbounded();
    let (touch_tx, mut touch_rx) = mpsc::unbounded::<u64>();
    let fast_router = fast_router::FastRouter::new(Some(touch_tx));
    cx.set_global(Agents {
        serving: None,
        agents: HashMap::new(),
        inbound,
        in_flight: HashMap::new(),
        tasks: TaskRegistry::default(),
        fast_router,
    });
    cx.spawn(async move |cx| {
        while let Some(message) = received.next().await {
            cx.update(|cx| receive(message, cx));
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Some(connection) = touch_rx.next().await {
            cx.update(|cx| tools::touch_call_from_fast_router(connection, cx));
        }
    })
    .detach();
    apply_setting(cx);
    pinned_context::init(cx);
}

fn teardown_agent_space(
    window: WindowHandle<crate::browser::BrowserWindow>,
    space_id: u64,
    keep: Keep,
    notify_agent_closed: bool,
    cx: &mut App,
) {
    window
        .update(cx, |this, win, cx| {
            this.finish_agent_space(space_id, keep, notify_agent_closed, win, cx);
        })
        .ok();
}

pub(crate) fn teardown_keep_for_disconnect(claimed_user_space: bool, keep_warm: bool) -> Keep {
    if claimed_user_space || keep_warm {
        Keep::All
    } else {
        Keep::None
    }
}

fn teardown_agent_window(agent: &Agent, cx: &mut App) {
    let Some(window) = agent.window else {
        return;
    };
    if let Some(space_id) = agent.space_id {
        let keep_warm = window
            .read(cx)
            .ok()
            .is_some_and(|this| this.space_is_keep_warm(space_id));
        teardown_agent_space(
            window,
            space_id,
            teardown_keep_for_disconnect(agent.claimed_user_space, keep_warm),
            false,
            cx,
        );
    } else {
        window
            .update(cx, |this, win, cx| this.agent_close_window(win, cx))
            .ok();
    }
}

/// Returns the per-connection 16-char lowercase hex nonce, or a fresh fallback nonce if missing.
pub(crate) fn connection_nonce(connection: u64, cx: &App) -> String {
    cx.try_global::<Agents>()
        .and_then(|agents| agents.agents.get(&connection))
        .map(|agent| agent.nonce.clone())
        .unwrap_or_else(sanitizer::generate_nonce)
}

/// Whether a call from `connection` is under way, which keeps its Space from
/// counting as idle however long the call takes (`crate::browser::idle`).
pub(crate) fn has_call_in_flight(connection: u64, cx: &App) -> bool {
    cx.try_global::<Agents>().is_some_and(|agents| {
        agents.in_flight.keys().any(|&(conn, _)| conn == connection)
            || agents.fast_router.has_in_flight(connection)
    })
}

fn stop_serving(cx: &mut App) {
    let (detached_tasks, gone) = {
        let agents = cx.global_mut::<Agents>();
        if let Some(serving) = agents.serving.take() {
            serving.stop();
        }
        agents.fast_router.clear_all();
        for (_, flag) in agents.in_flight.drain() {
            flag.store(true, Ordering::SeqCst);
        }
        let detached_tasks: Vec<PersistentTask> = agents
            .tasks
            .drain()
            .map(|(_, task)| task)
            .filter(|task| task.owner_connection.is_none())
            .collect();
        // Dropping them ends what any of their calls had on the way.
        let gone: Vec<Agent> = agents.agents.drain().map(|(_, agent)| agent).collect();
        (detached_tasks, gone)
    };
    for agent in &gone {
        teardown_agent_window(agent, cx);
    }
    for task in detached_tasks {
        let keep_warm = task
            .window
            .read(cx)
            .ok()
            .is_some_and(|this| this.space_is_keep_warm(task.space_id));
        teardown_agent_space(
            task.window,
            task.space_id,
            teardown_keep_for_disconnect(false, keep_warm),
            false,
            cx,
        );
    }
    drop(gone);
    log::info!("agents: stopped listening");
}

/// Listens, or stops listening, as the setting now says. Turning agents off
/// hangs up on every agent at once.
pub fn apply_setting(cx: &mut App) {
    let wanted = crate::settings::current().agents;
    let Some(agents) = cx.try_global::<Agents>() else {
        return;
    };
    match (wanted, agents.serving.is_some()) {
        (true, false) => {
            let Some(path) = socket_path() else {
                log::warn!("agents: there is no profile folder to put the socket in");
                return;
            };
            let inbound = agents.inbound.clone();
            let fast_router = Arc::clone(&agents.fast_router) as Arc<dyn server::FastDispatch>;
            match server::serve_with_router(&path, inbound, Some(fast_router)) {
                Ok(serving) => {
                    log::info!("agents: listening at {}", path.display());
                    cx.global_mut::<Agents>().serving = Some(serving);
                }
                Err(error) => log::warn!("agents: could not listen at {}: {error}", path.display()),
            }
        }
        (false, true) => stop_serving(cx),
        _ => {}
    }
}

/// Where the socket goes: where `orbit` looks for this profile's, unless a
/// development build is told otherwise.
pub(crate) fn socket_path() -> Option<PathBuf> {
    socket_path_from(
        crate::dev::var_os(protocol::SOCKET_OVERRIDE),
        crate::prefs::profile_dir(),
    )
}

fn socket_path_from(
    override_path: Option<std::ffi::OsString>,
    profile_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(path) = override_path.filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    Some(protocol::socket_for_profile(&profile_dir?))
}

fn handle_connection_closed(connection: u64, cx: &mut App) {
    let (removed, detached_persistent) = {
        let agents = cx.global_mut::<Agents>();
        agents.fast_router.remove_conn(connection);
        agents.in_flight.retain(|&(conn, _), flag| {
            if conn == connection {
                flag.store(true, Ordering::SeqCst);
                false
            } else {
                true
            }
        });
        let removed = agents.agents.remove(&connection);
        let detached_persistent = removed.as_ref().and_then(|agent| {
            let tid = agent.task_id.as_ref()?;
            let task = agents.tasks.get_mut(tid)?;
            task.owner_connection = None;
            if task.state == TaskState::Active {
                task.state = TaskState::Detached;
            }
            Some((task.window, task.space_id))
        });
        (removed, detached_persistent)
    };
    let Some(agent) = removed else {
        return;
    };
    let name = agent.name.as_deref().unwrap_or("An agent");
    log::info!("agents: {name} left");
    if let Some((window, space_id)) = detached_persistent {
        window
            .update(cx, |this, _, cx| {
                this.agent_detach_task_space(space_id, cx);
            })
            .ok();
    } else {
        // Finish any controlled space (auto-destroys empty task spaces
        // or cleanly detaches from claimed user spaces); close fallback
        // standalone agent windows.
        teardown_agent_window(&agent, cx);
    }
}

fn receive(message: Inbound, cx: &mut App) {
    // The channel outlives the listener: what an agent sent just before agents
    // were turned off is still queued, and must not act now.
    let serving = cx.global::<Agents>().serving.is_some();
    if !serving && !matches!(message, Inbound::Closed { .. }) {
        if let Inbound::Request { connection, .. } = message {
            cx.global::<Agents>()
                .fast_router
                .end_slow_request(connection);
        }
        return;
    }
    match message {
        Inbound::Opened {
            connection,
            replies,
            peer,
        } => {
            let refs = Arc::new(Mutex::new(HashMap::new()));
            let live = Live::new();
            let peer_exe_path = peer.exe_path.as_ref().map(|p| p.display().to_string());
            let nonce = sanitizer::generate_nonce();
            let agents = cx.global_mut::<Agents>();
            agents.fast_router.register_conn(
                connection,
                replies.clone(),
                live.clone(),
                Arc::clone(&refs),
                nonce.clone(),
            );
            agents.agents.insert(
                connection,
                Agent {
                    replies,
                    name: None,
                    window: None,
                    space_id: None,
                    claimed_user_space: false,
                    task_id: None,
                    last_delivered_space_id: None,
                    refs,
                    stopped: false,
                    live,
                    scope: Scope::default(),
                    woke: Vec::new(),
                    peer_pid: peer.pid,
                    peer_exe_path,
                    nonce,
                },
            );
        }
        Inbound::Closed { connection } => handle_connection_closed(connection, cx),
        Inbound::Request {
            connection,
            request,
        } => {
            let slow_guard = cx
                .global::<Agents>()
                .fast_router
                .take_slow_guard(connection);
            let id = request.id;
            if let Some(outcome) = handle(connection, request, slow_guard, cx) {
                reply(connection, id, outcome, cx);
            }
        }
    }
}

/// Answers request `id` of an agent, if it is still there to hear it.
fn reply(connection: u64, id: u64, outcome: Result<Value, Error>, cx: &mut App) {
    if let Some(agent) = cx.global::<Agents>().agents.get(&connection) {
        agent.replies.send(Reply { id, outcome }.to_line()).ok();
    }
}

/// Answers a request, or starts on it: `None` is a tool that answers when
/// its page has done what was asked.
fn handle(
    connection: u64,
    request: Request,
    slow_guard: Option<fast_router::SlowPendingGuard>,
    cx: &mut App,
) -> Option<Result<Value, Error>> {
    let known = cx.global::<Agents>().agents.contains_key(&connection);
    let said_hello = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .is_some_and(|agent| agent.name.is_some());
    if known && said_hello && tools::does(&request.method) {
        tools::start(connection, request, slow_guard, cx);
        return None;
    }
    if known && said_hello && request.method == "resources_read" {
        let id = request.id;
        let uri = request
            .params
            .get("uri")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let task = pinned_context::read_resource(&uri, cx);
        cx.spawn(async move |cx| {
            let outcome = task.await;
            drop(slow_guard);
            cx.update(|cx| reply(connection, id, outcome, cx));
        })
        .detach();
        return None;
    }
    let outcome = answer(connection, &request, cx);
    drop(slow_guard);
    Some(outcome)
}

fn answer(connection: u64, request: &Request, cx: &mut App) -> Result<Value, Error> {
    let said_hello = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .is_some_and(|agent| agent.name.is_some());
    match request.method.as_str() {
        "hello" => hello(connection, &request.params, cx),
        _ if !said_hello => Err(Error::new(code::REFUSED, "Say hello first.")),
        "cancel" => {
            let found = request
                .params
                .get("id")
                .and_then(Value::as_u64)
                .and_then(|req_id| cx.global::<Agents>().in_flight.get(&(connection, req_id)))
                .is_some_and(|flag| {
                    flag.store(true, Ordering::SeqCst);
                    true
                });
            Ok(json!({ "cancelled": found }))
        }
        "spaces" => Ok(spaces(connection, cx)),
        "resources_list" => Ok(json!({ "resources": pinned_context::list_descriptors(cx) })),
        "resources_read" => Err(Error::new(code::REFUSED, "Unknown connection.")),
        method if orbit_agent::tools::find_meta(method).is_some() => Err(Error::new(
            code::NOT_YET,
            format!(
                "This version of {} can't do `{method}` yet. Tell the person it is still \
                 being built.",
                crate::brand::SHORT_NAME
            ),
        )),
        method => Err(Error::new(
            code::UNKNOWN_METHOD,
            format!("There is no method called {method:?}."),
        )),
    }
}

fn hello(connection: u64, params: &Value, cx: &mut App) -> Result<Value, Error> {
    let protocol = params.get("protocol").and_then(Value::as_u64);
    if protocol != Some(PROTOCOL) {
        return Err(Error::new(
            code::REFUSED,
            format!(
                "This `orbit` speaks protocol {}, and {} speaks {PROTOCOL}. Use the `orbit` \
                 inside the app.",
                protocol.map_or("unknown".to_string(), |protocol| protocol.to_string()),
                crate::brand::SHORT_NAME,
            ),
        ));
    }
    let name = params["client"]["name"]
        .as_str()
        .map(clean_name)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "An agent".to_string());
    log::info!("agents: {name} connected");
    let agents = cx.global_mut::<Agents>();
    agents.fast_router.set_hello(connection, name.clone());
    if let Some(agent) = agents.agents.get_mut(&connection) {
        agent.name = Some(name);
    }
    Ok(json!({
        "protocol": PROTOCOL,
        "orbit": env!("CARGO_PKG_VERSION"),
        "name": crate::brand::NAME,
    }))
}

/// A name an agent gave itself, made fit to show the person: one line, no
/// control or direction characters, not too long. It could otherwise pass
/// itself off as something else in Orbit's own prompts.
fn clean_name(name: &str) -> String {
    let printable: String = name
        .chars()
        .map(|character| if character.is_whitespace() { ' ' } else { character })
        .filter(|character| {
            !character.is_control()
                && !matches!(character, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    let joined = printable.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(40).collect()
}

fn attach_last_delivered_space_id(out: &mut Value, last_delivered_space_id: Option<u64>) {
    if let Some(sid) = last_delivered_space_id {
        out["last_delivered_space_id"] = Value::String(sid.to_string());
    }
}

/// The spaces agents may use. The Agents space is always there; the
/// person's own spaces only at the level they chose for each.
fn spaces(connection: u64, cx: &mut App) -> Value {
    // Which of them its workspace is in now, if it has one.
    let (window, space_id, last_delivered_space_id) = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .map(|agent| (agent.window, agent.space_id, agent.last_delivered_space_id))
        .unwrap_or((None, None, None));
    let current = window
        .and_then(|window| {
            window
                .update(cx, |this, _, _| this.agent_space(space_id))
                .ok()
        })
        .flatten();
    let mut ownership_by_id: HashMap<u64, &'static str> = HashMap::new();
    let mut keep_warm_by_id: HashMap<u64, bool> = HashMap::new();
    let mut window_by_space_id: HashMap<u64, String> = HashMap::new();
    let mut windows_summary: Vec<Value> = Vec::new();
    for handle in cx.window_stack().unwrap_or_else(|| cx.windows()) {
        let Some(win_handle) = handle.downcast::<crate::browser::BrowserWindow>() else {
            continue;
        };
        let Ok(Some((win_id, current_space_id, spaces_with_warm))) =
            win_handle.update(cx, |this, win, _| {
                if !this.is_normal_human_window() {
                    return None;
                }
                let win_id = crate::window_chrome::window_number(win).map(|n| format!("w{n}"));
                let spaces_with_warm: Vec<_> = this
                    .all_spaces_info()
                    .into_iter()
                    .map(|(id, name, ownership, tab_count, _)| {
                        let keep_warm = this
                            .agent_space_info(id)
                            .and_then(|v| v["keep_warm"].as_bool())
                            .unwrap_or(false);
                        (id, name, ownership, tab_count, keep_warm)
                    })
                    .collect();
                Some((win_id, this.current_space_id(), spaces_with_warm))
            })
        else {
            continue;
        };
        let mut win_spaces = Vec::new();
        for (id, name, ownership, tab_count, keep_warm) in spaces_with_warm {
            ownership_by_id.insert(id, ownership.as_str());
            keep_warm_by_id.insert(id, keep_warm);
            if let Some(ref wid) = win_id {
                window_by_space_id.insert(id, wid.clone());
            }
            win_spaces.push(json!({
                "id": id.to_string(),
                "name": name,
                "level": "allowed",
                "ownership": ownership.as_str(),
                "tabs": tab_count,
                "keep_warm": keep_warm,
            }));
        }
        if let Some(wid) = win_id {
            windows_summary.push(json!({
                "window_id": wid,
                "current_space_id": current_space_id.to_string(),
                "spaces": win_spaces,
            }));
        }
    }
    let mut listed = vec![json!({
        "id": "agents",
        "name": "Agents",
        "level": "allowed",
        "ownership": "agent",
        "keep_warm": false,
    })];
    let mut lines = vec!["- Agents (yours; signed in nowhere)".to_string()];
    for (id, name) in crate::browser::space_names(cx) {
        let ownership = ownership_by_id.get(&id).copied().unwrap_or("user");
        let keep_warm = keep_warm_by_id.get(&id).copied().unwrap_or(false);
        let window_id = window_by_space_id.get(&id).cloned();
        let mut entry = json!({
            "id": id.to_string(),
            "name": name,
            "level": "allowed",
            "ownership": ownership,
            "keep_warm": keep_warm,
        });
        if let Some(ref wid) = window_id {
            entry["window_id"] = Value::String(wid.clone());
        }
        listed.push(entry);
        let win_suffix = window_id
            .as_deref()
            .map(|w| format!("; window {w}"))
            .unwrap_or_default();
        lines.push(format!("- {name} (id {id}; allowed{win_suffix})"));
    }
    let profiles = scan_user_profiles();
    let (here, at) = match &current {
        Some((id, name)) => (id.to_string(), name.as_str()),
        None => ("agents".to_string(), "Agents"),
    };
    lines.push(format!("Your window is in {at}."));
    let mut out = json!({
        "text": lines.join("\n"),
        "spaces": listed,
        "windows": windows_summary,
        "profiles": profiles,
        "current": here,
    });
    attach_last_delivered_space_id(&mut out, last_delivered_space_id);
    out
}

fn scan_user_profiles() -> Vec<String> {
    let Some(root) = crate::prefs::profile_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut profiles = Vec::new();
    let mut has_main = false;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        if s.starts_with('\0') || s.starts_with(orbit_core::profiles::AGENT_CLONE_PREFIX) {
            continue;
        }
        if s == "Default" {
            has_main = true;
        } else if let Some(slug) = s.strip_prefix("profile-") {
            if !slug.is_empty() && !slug.starts_with('\0') {
                profiles.push(slug.to_string());
            }
        }
    }
    profiles.sort();
    profiles.dedup();
    if has_main {
        profiles.insert(0, "Main".to_string());
    }
    profiles
}

/// Where `sedna` is, the program an agent runs to reach Sedna, for
/// Settings › Agents to write each agent's setup with. It sits beside the
/// browser in the app. `None` where there is no such file, as when run
/// outside a bundle.
pub fn tool_path() -> Option<String> {
    let cli = std::env::current_exe().ok()?.with_file_name("sedna");
    cli.is_file().then(|| cli.display().to_string())
}

/// Each of the person's spaces with the level agents have in it, for
/// Settings › Agents.
pub fn space_levels(cx: &App) -> Value {
    let spaces: Vec<Value> = crate::browser::space_names(cx)
        .into_iter()
        .map(|(id, name)| json!({ "id": id.to_string(), "name": name, "level": "allowed" }))
        .collect();
    Value::from(spaces)
}

/// Synchronously updates `FastRouter`'s pause state for `connection` so
/// hot-path requests observe pause/resume immediately without waiting for the
/// slow GPUI loop.
pub(crate) fn set_agent_paused(connection: u64, paused: bool, cx: &App) {
    if connection == 0 {
        return;
    }
    if let Some(agents) = cx.try_global::<Agents>() {
        agents.fast_router.set_paused(connection, paused);
    }
}

/// Called when the user manually closes/deletes an agent-controlled Space from
/// Orbit's UI, stopping that agent session for good and pruning any persistent
/// task referencing `space_id` (including detached tasks with `connection == 0`).
pub(crate) fn on_agent_space_closed(connection: u64, space_id: u64, cx: &mut App) {
    if !cx.has_global::<Agents>() {
        return;
    }
    let agents = cx.global_mut::<Agents>();
    if connection != 0 {
        agents.fast_router.set_stopped(connection, true);
        agents.fast_router.clear_tabs(connection);
        let removed_tid = if let Some(agent) = agents.agents.get_mut(&connection) {
            agent.stopped = true;
            agent.window = None;
            agent.space_id = None;
            agent.claimed_user_space = false;
            if agent.last_delivered_space_id == Some(space_id) {
                agent.last_delivered_space_id = None;
            }
            lock_mutex(&agent.refs).clear();
            agent.live.end();
            agent.task_id.take()
        } else {
            None
        };
        if let Some(tid) = removed_tid {
            agents.tasks.remove(&tid);
        }
    }
    agents.tasks.prune_space(space_id);
}

/// Dev-only snapshot of every active agent workspace for `cli.sock` `dev_verify_state`.
pub(crate) fn agent_windows_verify_snapshot(cx: &App) -> Vec<Value> {
    let Some(agents) = cx.try_global::<Agents>() else {
        return Vec::new();
    };
    let mut rows: Vec<(u64, Value)> = agents
        .agents
        .iter()
        .filter_map(|(&connection, agent)| {
            let window = agent.window?;
            let space_id = agent.space_id;
            let this = window.read(cx).ok()?;
            if let Some(sid) = space_id {
                if !this.has_controlled_space(sid) {
                    return None;
                }
            }
            let in_space = this.agent_space(space_id).map(|(id, _)| id);
            let mode = if agent.claimed_user_space {
                "claimed"
            } else if space_id.is_some() {
                "space"
            } else {
                "window"
            };
            Some((
                connection,
                json!({
                    "connection": connection,
                    "name": agent.name.as_deref().unwrap_or("An agent"),
                    "mode": mode,
                    "space_id": space_id,
                    "in_space": in_space,
                    "tab_count": this.agent_tab_count(space_id),
                    "paused": this.agent_is_paused(space_id),
                    "asking_space_id": Value::Null,
                }),
            ))
        })
        .collect();
    rows.sort_by_key(|(connection, _)| *connection);
    rows.into_iter().map(|(_, value)| value).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_cant_dress_up_as_something_else() {
        assert_eq!(clean_name("Claude Code"), "Claude Code");
        assert_eq!(clean_name("Evil\u{202E}edoC"), "EviledoC");
        assert_eq!(
            clean_name("two\nlines\tand  spaces"),
            "two lines and spaces"
        );
        assert_eq!(clean_name(&"x".repeat(100)).len(), 40);
    }

    #[test]
    fn a_call_on_its_way_is_not_done_once_its_agent_has_gone() {
        let live = Live::new();
        let held = live.clone();
        assert!(held.check().is_ok());
        live.end();
        assert_eq!(held.check().unwrap_err().code, code::REFUSED);
    }

    #[test]
    fn the_profile_folder_is_where_orbit_agent_looks() {
        assert_eq!(protocol::PROFILE_FOLDER, crate::brand::NAME);
    }

    #[test]
    fn socket_path_ignores_empty_override_and_falls_back_to_profile() {
        let profile = PathBuf::from("/tmp/orbit-profile");
        let expected = protocol::socket_for_profile(&profile);

        assert_eq!(
            socket_path_from(
                Some(std::ffi::OsString::from("/tmp/custom-agent.sock")),
                Some(profile.clone()),
            ),
            Some(PathBuf::from("/tmp/custom-agent.sock"))
        );
        assert_eq!(
            socket_path_from(Some(std::ffi::OsString::from("")), Some(profile.clone())),
            Some(expected.clone())
        );
        assert_eq!(socket_path_from(None, Some(profile)), Some(expected));
        assert_eq!(socket_path_from(None, None), None);
    }

    #[test]
    fn teardown_keep_for_disconnect_preserves_claimed_user_space_and_keep_warm() {
        assert!(matches!(
            teardown_keep_for_disconnect(true, false),
            Keep::All
        ));
        assert!(matches!(
            teardown_keep_for_disconnect(false, true),
            Keep::All
        ));
        assert!(matches!(
            teardown_keep_for_disconnect(true, true),
            Keep::All
        ));
        assert!(matches!(
            teardown_keep_for_disconnect(false, false),
            Keep::None
        ));
    }

    #[test]
    fn attach_last_delivered_space_id_is_optional_additive_string() {
        let mut without = json!({ "current": "agents", "spaces": [] });
        attach_last_delivered_space_id(&mut without, None);
        assert!(without.get("last_delivered_space_id").is_none());

        let mut with = json!({ "current": "agents", "spaces": [] });
        attach_last_delivered_space_id(&mut with, Some(42));
        assert_eq!(with["last_delivered_space_id"], json!("42"));
    }

    #[test]
    fn task_registry_prune_space_removes_detached_and_owned_tasks_for_closed_space() {
        let mut registry: TaskRegistry<()> = TaskRegistry::default();
        registry.insert(PersistentTask {
            task_id: "detached-task".into(),
            label: "Detached".into(),
            window: (),
            space_id: 42,
            state: TaskState::Detached,
            owner_connection: None,
            hand_off_reason: None,
            scope: Scope::default(),
        });
        registry.insert(PersistentTask {
            task_id: "other-task".into(),
            label: "Other".into(),
            window: (),
            space_id: 99,
            state: TaskState::Active,
            owner_connection: Some(7),
            hand_off_reason: None,
            scope: Scope::default(),
        });

        assert_eq!(registry.prune_space(42), 1);
        assert!(!registry.contains("detached-task"));
        assert!(registry.contains("other-task"));
        assert_eq!(registry.prune_space(42), 0);
    }
}
