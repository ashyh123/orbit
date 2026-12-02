//! Agents outside Orbit, such as Claude Code, using the browser.
//!
//! Orbit has no AI in it. With Settings › Agents › Let agents use Orbit on,
//! it listens on a socket in its profile folder, and an agent reaches it
//! through `orbit mcp` (the `orbit-agent` crate). Each connection is one
//! agent. See `docs/agents.md` for the whole design.
//!
//! - [`server`]: the socket's threads.
//! - [`access`]: which of the person's spaces agents may use.
//! - [`snapshot`]: a page as an agent reads it.
//!
//! - [`tools`]: what each tool does, in the agent's own window
//!   (`browser/agent.rs`).
//! - [`page`]: reading a page and acting in it, over DevTools.
//!
//! What is built so far: the socket, the agent's window, the tools that work
//! in it, going into those of the person's spaces they have opened to agents,
//! and taking over the person's own windows via `take_over`.

pub mod access;
pub mod page;
pub mod server;
pub mod snapshot;
pub mod tools;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use futures::{channel::mpsc, StreamExt};
use gpui::{App, Global, WindowHandle};
use orbit_agent::protocol::{self, code, Error, Reply, Request, PROTOCOL};
use serde_json::{json, Value};

use self::{
    access::{Access, AccessCache, Level},
    server::{Inbound, Replies, Serving},
};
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
    /// The refs of its latest snapshot of each tab.
    refs: HashMap<u64, tools::TabRefs>,
    /// The person closed its space or window, which stops it for good.
    stopped: bool,
    /// Which of the person's spaces its workspace is in, and on what terms:
    /// `None` in the Agents space.
    in_space: Option<(u64, Entry)>,
    /// What its next call is told instead of being done: why its workspace was
    /// sent back to the Agents space or detached.
    notice: Option<Error>,
    /// Ends when the agent goes, or is sent out of a space, so that what its
    /// calls still had on the way is not done.
    live: Live,
}

impl Drop for Agent {
    // Gone from the list, as when it disconnects or agents are turned off:
    // nothing it asked for is done after this.
    fn drop(&mut self) {
        self.live.end();
    }
}

/// How an agent's window came into one of the person's spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    /// The space was Allowed, or the person pressed Always allow.
    Allowed,
    /// The space asks first, and the person pressed Allow once.
    Once,
}

/// Whether an agent that came into a space on `entry` may stay there at the
/// level the space has now. It is asked on every call: a level lowered
/// takes effect at once.
fn may_stay(level: Level, entry: Entry) -> bool {
    match level {
        Level::Allowed => true,
        // Only on the person's answer to this very agent's question.
        Level::Ask => entry == Entry::Once,
        Level::NoAccess => false,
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

impl<W> TaskRegistry<W> {
    pub(crate) fn insert(&mut self, task: PersistentTask<W>) -> Option<PersistentTask<W>> {
        self.tasks.insert(task.task_id.clone(), task)
    }

    pub(crate) fn contains(&self, task_id: &str) -> bool {
        self.tasks.contains_key(task_id)
    }

    pub(crate) fn get(&self, task_id: &str) -> Option<&PersistentTask<W>> {
        self.tasks.get(task_id)
    }

    pub(crate) fn get_mut(&mut self, task_id: &str) -> Option<&mut PersistentTask<W>> {
        self.tasks.get_mut(task_id)
    }

    pub(crate) fn remove(&mut self, task_id: &str) -> Option<PersistentTask<W>> {
        self.tasks.remove(task_id)
    }

    pub(crate) fn retain(&mut self, f: impl FnMut(&String, &mut PersistentTask<W>) -> bool) {
        self.tasks.retain(f);
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &PersistentTask<W>> {
        self.tasks.values()
    }

    pub(crate) fn drain(&mut self) -> impl Iterator<Item = (String, PersistentTask<W>)> + '_ {
        self.tasks.drain()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.tasks.len()
    }
}

struct Agents {
    serving: Option<Serving>,
    agents: HashMap<u64, Agent>,
    inbound: mpsc::UnboundedSender<Inbound>,
    access: AccessCache,
    in_flight: HashMap<(u64, u64), Arc<AtomicBool>>,
    tasks: TaskRegistry,
}

impl Global for Agents {}

/// Starts listening if agents are on. Once, at launch.
pub fn init(cx: &mut App) {
    let (inbound, mut received) = mpsc::unbounded();
    cx.set_global(Agents {
        serving: None,
        agents: HashMap::new(),
        inbound,
        access: AccessCache::default(),
        in_flight: HashMap::new(),
        tasks: TaskRegistry::default(),
    });
    cx.spawn(async move |cx| {
        while let Some(message) = received.next().await {
            cx.update(|cx| receive(message, cx));
        }
    })
    .detach();
    apply_setting(cx);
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
            match server::serve(&path, inbound) {
                Ok(serving) => {
                    log::info!("agents: listening at {}", path.display());
                    cx.global_mut::<Agents>().serving = Some(serving);
                }
                Err(error) => log::warn!("agents: could not listen at {}: {error}", path.display()),
            }
        }
        (false, true) => {
            let agents = cx.global_mut::<Agents>();
            if let Some(serving) = agents.serving.take() {
                serving.stop();
            }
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
            for agent in &gone {
                if let Some(window) = agent.window {
                    if let Some(space_id) = agent.space_id {
                        let tab_ids = window
                            .read(cx)
                            .ok()
                            .map(|this| this.agent_tab_ids(Some(space_id)))
                            .unwrap_or_default();
                        for tab_id in tab_ids {
                            tools::evict_tab_lock(tab_id);
                        }
                        let targets = window
                            .read(cx)
                            .ok()
                            .map(|this| this.agent_tab_targets(Some(space_id), cx))
                            .unwrap_or_default();
                        for target in targets {
                            page::Page::detach_and_evict(&target);
                        }
                        window
                            .update(cx, |this, win, cx| {
                                this.finish_agent_space(space_id, Keep::None, false, win, cx);
                            })
                            .ok();
                    } else {
                        window
                            .update(cx, |this, win, cx| this.agent_close_window(win, cx))
                            .ok();
                    }
                }
            }
            for task in detached_tasks {
                let tab_ids = task
                    .window
                    .read(cx)
                    .ok()
                    .map(|this| this.agent_tab_ids(Some(task.space_id)))
                    .unwrap_or_default();
                for tab_id in tab_ids {
                    tools::evict_tab_lock(tab_id);
                }
                let targets = task
                    .window
                    .read(cx)
                    .ok()
                    .map(|this| this.agent_tab_targets(Some(task.space_id), cx))
                    .unwrap_or_default();
                for target in targets {
                    page::Page::detach_and_evict(&target);
                }
                task.window
                    .update(cx, |this, win, cx| {
                        this.finish_agent_space(task.space_id, Keep::None, false, win, cx);
                    })
                    .ok();
            }
            drop(gone);
            log::info!("agents: stopped listening");
        }
        _ => {}
    }
}

/// Where the socket goes: where `orbit` looks for this profile's, unless a
/// development build is told otherwise.
fn socket_path() -> Option<PathBuf> {
    if let Ok(path) = crate::dev::var(protocol::SOCKET_OVERRIDE) {
        return Some(PathBuf::from(path));
    }
    Some(protocol::socket_for_profile(&crate::prefs::profile_dir()?))
}

fn receive(message: Inbound, cx: &mut App) {
    match message {
        Inbound::Opened {
            connection,
            replies,
        } => {
            cx.global_mut::<Agents>().agents.insert(
                connection,
                Agent {
                    replies,
                    name: None,
                    window: None,
                    space_id: None,
                    claimed_user_space: false,
                    task_id: None,
                    refs: HashMap::new(),
                    stopped: false,
                    in_space: None,
                    notice: None,
                    live: Live::new(),
                },
            );
        }
        Inbound::Closed { connection } => {
            let (removed, detached_persistent) = {
                let agents = cx.global_mut::<Agents>();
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
            if let Some(agent) = removed {
                let name = agent.name.as_deref().unwrap_or("An agent");
                log::info!("agents: {name} left");
                if let Some((window, space_id)) = detached_persistent {
                    window
                        .update(cx, |this, _, cx| {
                            this.agent_detach_task_space(space_id, cx);
                        })
                        .ok();
                } else if let Some(window) = agent.window {
                    // Finish any controlled space (auto-destroys empty task spaces
                    // or cleanly detaches from claimed user spaces); close fallback
                    // standalone agent windows.
                    if let Some(space_id) = agent.space_id {
                        let tab_ids = window
                            .read(cx)
                            .ok()
                            .map(|this| this.agent_tab_ids(Some(space_id)))
                            .unwrap_or_default();
                        for tab_id in tab_ids {
                            tools::evict_tab_lock(tab_id);
                        }
                        let targets = window
                            .read(cx)
                            .ok()
                            .map(|this| this.agent_tab_targets(Some(space_id), cx))
                            .unwrap_or_default();
                        for target in targets {
                            page::Page::detach_and_evict(&target);
                        }
                        window
                            .update(cx, |this, win, cx| {
                                this.finish_agent_space(space_id, Keep::None, false, win, cx);
                            })
                            .ok();
                    } else {
                        window
                            .update(cx, |this, win, cx| this.agent_close_window(win, cx))
                            .ok();
                    }
                }
            }
        }
        Inbound::Request {
            connection,
            request,
        } => {
            let id = request.id;
            if let Some(outcome) = handle(connection, request, cx) {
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
fn handle(connection: u64, request: Request, cx: &mut App) -> Option<Result<Value, Error>> {
    let known = cx.global::<Agents>().agents.contains_key(&connection);
    let said_hello = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .is_some_and(|agent| agent.name.is_some());
    if known && said_hello && tools::does(&request.method) {
        tools::start(connection, request, cx);
        return None;
    }
    Some(answer(connection, &request, cx))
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
        method if orbit_agent::tools::find(method).is_some() => Err(Error::new(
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
    if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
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

/// The spaces agents may use. The Agents space is always there; the
/// person's own spaces only at the level they chose for each.
fn spaces(connection: u64, cx: &mut App) -> Value {
    // Which of them its workspace is in now, if it has one.
    let (window, space_id) = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .map(|agent| (agent.window, agent.space_id))
        .unwrap_or((None, None));
    let current = window
        .and_then(|window| {
            window
                .update(cx, |this, _, _| this.agent_space(space_id))
                .ok()
        })
        .flatten();
    let ownership_by_id: HashMap<u64, &'static str> = crate::browser::frontmost_window(cx)
        .and_then(|win| win.read(cx).ok().map(|this| this.all_spaces_info()))
        .unwrap_or_default()
        .into_iter()
        .map(|(id, _, ownership, _, _)| (id, ownership.as_str()))
        .collect();
    let access = cx.global_mut::<Agents>().access.get().clone();
    let mut listed = vec![json!({
        "id": "agents",
        "name": "Agents",
        "level": "allowed",
        "ownership": "agent",
    })];
    let mut lines = vec!["- Agents (yours; signed in nowhere)".to_string()];
    for (id, name) in crate::browser::space_names(cx) {
        let level = access.level(id);
        if level == Level::NoAccess {
            continue;
        }
        let ownership = ownership_by_id.get(&id).copied().unwrap_or("user");
        listed.push(json!({
            "id": id.to_string(),
            "name": name,
            "level": level.as_str(),
            "ownership": ownership,
        }));
        let how = match level {
            Level::Ask => "asks the person first",
            _ => "allowed",
        };
        lines.push(format!("- {name} (id {id}; {how})"));
    }
    let (here, at) = match &current {
        Some((id, name)) => (id.to_string(), name.as_str()),
        None => ("agents".to_string(), "Agents"),
    };
    lines.push(format!("Your window is in {at}."));
    json!({
        "text": lines.join("\n"),
        "spaces": listed,
        "current": here,
    })
}

/// Where `orbit` is, the program an agent runs to reach this Orbit, for
/// Settings › Agents to write each agent's setup with. It sits beside the
/// browser in the app. `None` where there is no such file, as when run
/// outside a bundle.
pub fn tool_path() -> Option<String> {
    let orbit = std::env::current_exe().ok()?.with_file_name("orbit");
    orbit.is_file().then(|| orbit.display().to_string())
}

/// Each of the person's spaces with the level agents have in it, for
/// Settings › Agents. Spaces that are gone lose their level here.
pub fn space_levels(cx: &App) -> Value {
    let names = crate::browser::space_names(cx);
    let mut access = Access::load();
    access.keep_only(&names.iter().map(|(id, _)| *id).collect::<Vec<_>>());
    let spaces: Vec<Value> = names
        .into_iter()
        .map(|(id, name)| {
            json!({ "id": id.to_string(), "name": name, "level": access.level(id).as_str() })
        })
        .collect();
    Value::from(spaces)
}

/// Notes which of the person's spaces an agent's window is now in, and on
/// what terms: `None` for the Agents space.
pub(crate) fn note_space(connection: u64, space: Option<(u64, Entry)>, cx: &mut App) {
    if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
        agent.in_space = space;
    }
}

/// Called when the user manually closes/deletes an agent-controlled Space from
/// Orbit's UI, stopping that agent session for good.
pub(crate) fn on_agent_space_closed(connection: u64, cx: &mut App) {
    if !cx.has_global::<Agents>() {
        return;
    }
    let agents = cx.global_mut::<Agents>();
    let removed_tid = if let Some(agent) = agents.agents.get_mut(&connection) {
        agent.stopped = true;
        agent.window = None;
        agent.space_id = None;
        agent.claimed_user_space = false;
        agent.in_space = None;
        agent.refs.clear();
        agent.live.end();
        agent.task_id.take()
    } else {
        None
    };
    if let Some(tid) = removed_tid {
        agents.tasks.remove(&tid);
    }
}

/// The check every call makes, as it starts and again before it does
/// anything to a page: whether the space the agent is in still lets it in, at
/// the level it has now. If not, the agent goes back to the Agents space, its
/// tabs in that space close, and the agent is told why.
pub(crate) fn check_space(connection: u64, cx: &mut App) -> Result<(), Error> {
    let agent = cx
        .global_mut::<Agents>()
        .agents
        .get_mut(&connection)
        .ok_or_else(tools::gone)?;
    if let Some(notice) = agent.notice.take() {
        return Err(notice);
    }
    let (window, space_id, noted) = (agent.window, agent.space_id, agent.in_space);
    let Some(window) = window else {
        return Ok(());
    };
    let here = window
        .update(cx, |this, _, _| this.agent_space(space_id))
        .ok()
        .flatten();
    let Some((space, name)) = here else {
        return Ok(());
    };
    // A window that got there some other way, such as by a shortcut the
    // person pressed in it, came in on no answer of theirs.
    let entry = noted
        .filter(|(noted, _)| *noted == space)
        .map_or(Entry::Allowed, |(_, entry)| entry);
    let level = cx.global_mut::<Agents>().access.get().level(space);
    if may_stay(level, entry) {
        return Ok(());
    }
    send_back(connection, space, &name, level, cx);
    let agent = cx.global_mut::<Agents>().agents.get_mut(&connection);
    Err(agent
        .and_then(|agent| agent.notice.take())
        .unwrap_or_else(tools::gone))
}

/// Sends an agent out of one of the person's spaces, back to the Agents space,
/// and closes its tabs there. What its calls had on the way is not done, and
/// its next call is told why.
fn send_back(connection: u64, space: u64, name: &str, level: Level, cx: &mut App) {
    let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) else {
        return;
    };
    let claimed = agent.claimed_user_space;
    let window = agent.window;
    let space_id = agent.space_id;
    let was_in = agent.in_space.is_some_and(|(noted, _)| noted == space);
    if claimed {
        let in_window_space = window
            .and_then(|window| {
                window
                    .update(cx, |this, _, _| {
                        this.agent_space(space_id)
                            .is_some_and(|(id, _)| id == space)
                    })
                    .ok()
            })
            .unwrap_or(false);
        if !(in_window_space || was_in) {
            return;
        }
        if let (Some(window), Some(sid)) = (window, space_id) {
            let targets = window
                .read(cx)
                .ok()
                .map(|this| this.agent_tab_targets(Some(sid), cx))
                .unwrap_or_default();
            for target in targets {
                page::Page::detach_and_evict(&target);
            }
            window
                .update(cx, |this, win, cx| {
                    this.finish_agent_space(sid, Keep::None, false, win, cx);
                })
                .ok();
        }
        let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) else {
            return;
        };
        agent.window = None;
        agent.space_id = None;
        agent.claimed_user_space = false;
        agent.in_space = None;
        agent.refs.clear();
        agent.live.end();
        agent.live = Live::new();
        agent.notice = Some(Error::new(
            code::REFUSED,
            format!(
                "The person's space ({name}) is no longer open to agents, so Orbit detached you \
                 from their space."
            ),
        ));
        log::info!("agents: detached an agent from a claimed user space whose access was lowered");
        return;
    }
    let left = window
        .and_then(|window| {
            window
                .update(cx, |this, window, cx| {
                    this.agent_leaves_space(space_id, space, window, cx)
                })
                .ok()
        })
        .unwrap_or(false);
    if !(left || was_in) {
        return;
    }
    let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) else {
        return;
    };
    agent.in_space = None;
    agent.refs.clear();
    agent.live.end();
    agent.live = Live::new();
    let what = match level {
        Level::Ask => format!("set {name} to ask first again"),
        _ => format!("closed {name} to agents"),
    };
    agent.notice = Some(Error::new(
        code::REFUSED,
        format!(
            "Nothing was done: the person {what}, so your workspace is back in the Agents \
             space, signed in nowhere, and the tabs you had in {name} are closed. Tell them \
             what you were doing there. `spaces` lists where you may go now."
        ),
    ));
    log::info!("agents: sent an agent out of a space it may no longer be in");
}

/// After a space's level is lowered: every agent in it goes back to the Agents
/// space, with its tabs there closed, and a question about going into a space
/// now closed is taken back.
fn lowered(space: u64, name: &str, level: Level, cx: &mut App) {
    let Some(agents) = cx.try_global::<Agents>() else {
        return;
    };
    let active: Vec<(
        u64,
        WindowHandle<crate::browser::BrowserWindow>,
        Option<u64>,
    )> = agents
        .agents
        .iter()
        .filter_map(|(connection, agent)| Some((*connection, agent.window?, agent.space_id)))
        .collect();
    for (connection, window, space_id) in active {
        if level == Level::NoAccess {
            window
                .update(cx, |this, _, cx| {
                    this.agent_withdraws_question(space_id, space, cx)
                })
                .ok();
        }
        send_back(connection, space, name, level, cx);
    }
}

/// Sets one space's level, as Settings › Agents asks: `{"space": id,
/// "level": "none" | "ask" | "allowed"}`. A level lowered takes effect at
/// once, for agents already there too.
pub fn set_space_level(request: &Value, cx: &mut App) -> Result<(), String> {
    let space = match &request["space"] {
        Value::String(id) => id.parse::<u64>().ok(),
        other => other.as_u64(),
    }
    .and_then(|id| {
        crate::browser::space_names(cx)
            .into_iter()
            .find(|(space, _)| *space == id)
    })
    .ok_or("There is no such space")?;
    let (space, name) = space;
    let level = request["level"]
        .as_str()
        .and_then(Level::parse)
        .ok_or("A space's level is none, ask or allowed")?;
    let saved = if cx.has_global::<Agents>() {
        cx.global_mut::<Agents>().access.set(space, level)
    } else {
        Access::load().set(space, level)
    }
    .map_err(|error| format!("Could not save which spaces agents may use: {error}"));
    // Even if it could not be saved: what the person asked for is less.
    if level != Level::Allowed {
        lowered(space, &name, level, cx);
    }
    saved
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
                    "asking_space_id": this.agent_asking_space_id(space_id),
                }),
            ))
        })
        .collect();
    rows.sort_by_key(|(connection, _)| *connection);
    rows.into_iter().map(|(_, value)| value).collect()
}

/// Dev-only helper: answers a pending space-access prompt on any open agent
/// workspace (matching `space_id` if provided).
pub(crate) fn dev_answer_any_agent_ask(
    space_id: Option<u64>,
    grant: crate::browser::Grant,
    cx: &mut App,
) -> bool {
    let Some(agents) = cx.try_global::<Agents>() else {
        return false;
    };
    let mut active: Vec<(
        u64,
        WindowHandle<crate::browser::BrowserWindow>,
        Option<u64>,
    )> = agents
        .agents
        .iter()
        .filter_map(|(&connection, agent)| Some((connection, agent.window?, agent.space_id)))
        .collect();
    active.sort_by_key(|(connection, _, _)| *connection);
    for (_, window, owner_space_id) in active {
        let matches = window
            .read(cx)
            .ok()
            .and_then(|this| this.agent_asking_space_id(owner_space_id))
            .is_some_and(|asking_id| space_id.is_none_or(|wanted| wanted == asking_id));
        if matches
            && window
                .update(cx, |this, _, cx| {
                    this.dev_answer_agent_ask(owner_space_id, grant, cx)
                })
                .unwrap_or(false)
        {
            return true;
        }
    }
    false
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
    fn a_lowered_level_counts_at_once() {
        for entry in [Entry::Allowed, Entry::Once] {
            assert!(may_stay(Level::Allowed, entry));
            assert!(!may_stay(Level::NoAccess, entry));
        }
        // At Ask, only an agent the person let in themselves.
        assert!(may_stay(Level::Ask, Entry::Once));
        assert!(!may_stay(Level::Ask, Entry::Allowed));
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
}
