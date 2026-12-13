//! What each of an agent's tools does: the window's part on the main thread,
//! the page's part ([`super::page`]) off it, and the answer the agent reads.
//!
//! A tool takes as long as its page does, so each call runs as a task of its
//! own and answers when it is done.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

use base64::Engine as _;
use futures::FutureExt as _;
use gpui::{App, AsyncApp, Entity, WindowHandle};
use gpui_cef::{devtools::DevToolsFfi, DownloadState, RendererBridge, Webview};
use orbit_agent::{
    protocol::{code, Error, Request},
    scope::Scope as Guardrails,
};
use serde_json::{json, Value};

use super::{
    page::{
        describe_key_combo, parse_key_combo, FetchRequest, InputMode, MockRule, Page,
        ScreenshotOptions, SelectorState, Trouble, Wait, WatchCondition,
    },
    replies,
    snapshot::{self, Scope},
    Agents, Live, PersistentTask, TaskState,
};
use crate::browser::{
    profiles::AgentProfileMode, BrowserWindow, FinishOutcome, Go, Keep, WindowStart,
};

/// How long a page that was just opened gets to give its DevTools target.
const TARGET_TRIES: u32 = 530;
const TARGET_WAIT: Duration = Duration::from_millis(15);
/// How long `open` and `navigate` wait for the page to load before
/// answering. Past it they answer anyway, and say it is still loading.
const LOAD: Duration = Duration::from_secs(15);
/// How long `snapshot` waits for a page that is still loading.
const SNAPSHOT_LOAD: Duration = Duration::from_secs(5);
/// How long a click or a key that sent the page somewhere else waits for
/// the new page.
const FOLLOW: Duration = Duration::from_secs(10);

/// Target backing a snapshot ref: either a fast in-process renderer node or a
/// fallback CDP backend DOM node.
#[derive(Clone)]
enum RefTarget {
    Renderer {
        frame_id: String,
        node_id: u32,
        frame_offset: (f64, f64),
    },
    Cdp {
        node: i64,
        child_session: Option<String>,
    },
}

/// Stored metadata for one snapshot ref.
#[derive(Clone)]
struct RefEntry {
    called: String,
    target: RefTarget,
}

/// Cache key identifying a snapshot's view parameters:
/// `(interactive, scope, selector, root_ref, compact, fold_lists, max_bytes)`.
type SnapshotCacheKey = (
    bool,
    Scope,
    Option<String>,
    Option<String>,
    bool,
    bool,
    usize,
);

/// Bound on remembered per-view snapshot texts for `diff: true`.
const MAX_SNAPSHOT_VIEWS: usize = 16;

/// The refs an agent has seen in its snapshots of a tab's current document.
///
/// Snapshots of the same document accumulate: a scoped (selector, subtree or
/// viewport) snapshot refreshes the refs it saw and keeps the others, so a ref
/// stays usable until its element leaves the page (the action then answers
/// `stale_ref`) or the tab moves to a new document (the table resets).
pub struct TabRefs {
    /// The document they are into (`Page::document`).
    document: String,
    /// Each ref's target and human-readable label.
    nodes: HashMap<String, RefEntry>,
    /// Reverse map from backend DOM node ID to ref ID for stable CDP refs across snapshots.
    node_to_ref: HashMap<i64, String>,
    /// Reverse map from renderer `(frame_id, node_id)` to ref ID for stable renderer refs.
    renderer_refs: HashMap<(String, u32), String>,
    /// Next ref number to assign on this document.
    next_ref: usize,
    /// Latest snapshot text per view (`SnapshotCacheKey`), so `diff: true`
    /// compares a view against the same view rather than a differently scoped one.
    last_texts: HashMap<SnapshotCacheKey, String>,
    /// Dirty epoch from `RendererBridge` at the time of the last renderer snapshot.
    cached_epoch: u64,
    /// Cache key `(interactive, scope, selector, root_ref, compact, fold_lists, max_bytes)` for the last renderer snapshot.
    cached_key: Option<SnapshotCacheKey>,
    /// Cached `"<title>\n<url>"` heading for zero-cost cache hits.
    cached_heading: String,
    /// Ref count of the last snapshot, reported again on a cache hit.
    cached_ref_count: usize,
    /// Folded item count of the last snapshot, reported again on a cache hit when > 0.
    cached_folded: usize,
}

fn lock_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
) -> std::sync::MutexGuard<'_, HashMap<u64, TabRefs>> {
    super::lock_mutex(refs)
}

/// Folds a fresh snapshot's table into the tab's previous one.
///
/// On the same document the previous refs and per-view texts are kept and the
/// fresh snapshot's entries win; on a different document (navigation, reload)
/// the fresh table replaces everything.
fn merge_tab_refs(prev: Option<TabRefs>, mut fresh: TabRefs) -> TabRefs {
    let Some(prev) = prev.filter(|prev| prev.document == fresh.document) else {
        return fresh;
    };
    let mut nodes = prev.nodes;
    nodes.extend(fresh.nodes);
    fresh.nodes = nodes;
    let mut node_to_ref = prev.node_to_ref;
    node_to_ref.extend(fresh.node_to_ref);
    fresh.node_to_ref = node_to_ref;
    let mut renderer_refs = prev.renderer_refs;
    renderer_refs.extend(fresh.renderer_refs);
    fresh.renderer_refs = renderer_refs;
    fresh.next_ref = fresh.next_ref.max(prev.next_ref);
    let mut last_texts = prev.last_texts;
    if last_texts.len() >= MAX_SNAPSHOT_VIEWS {
        last_texts.clear();
    }
    last_texts.extend(fresh.last_texts);
    fresh.last_texts = last_texts;
    fresh
}

/// Per-tab async action mutexes so concurrent mutating input tools on the SAME
/// tab serialize cleanly while calls on DIFFERENT tabs run concurrently.
static TAB_LOCKS: OnceLock<std::sync::Mutex<HashMap<u64, Arc<futures::lock::Mutex<()>>>>> =
    OnceLock::new();

fn tab_lock(tab: u64) -> Arc<futures::lock::Mutex<()>> {
    let map = TAB_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = super::lock_mutex(map);
    Arc::clone(
        guard
            .entry(tab)
            .or_insert_with(|| Arc::new(futures::lock::Mutex::new(()))),
    )
}

/// Whether a call holds `tab`'s action lock right now, so its page must not
/// be unloaded under it (`crate::browser::idle`).
pub(crate) fn tab_is_locked(tab: u64) -> bool {
    let Some(map) = TAB_LOCKS.get() else {
        return false;
    };
    let lock = super::lock_mutex(map).get(&tab).cloned();
    lock.is_some_and(|lock| lock.try_lock().is_none())
}

pub(crate) fn evict_tab_lock(tab: u64) {
    if let Some(map) = TAB_LOCKS.get() {
        super::lock_mutex(map).remove(&tab);
    }
}

static NEXT_TASK_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_task_id() -> String {
    let seq = NEXT_TASK_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("task-{seq}")
}

/// Runs `request`, one of the tools that takes a window, and answers it.
pub fn start(
    connection: u64,
    request: Request,
    slow_guard: Option<super::fast_router::SlowPendingGuard>,
    cx: &mut App,
) {
    let allowed = if request.method == "wait_for_control" {
        refuse_if_stopped_or_closed(connection, true, cx)
    } else {
        may_act(connection, cx).map(|_| ())
    };
    if let Err(stopped) = allowed {
        drop(slow_guard);
        super::reply(connection, request.id, Err(stopped), cx);
        return;
    }
    hold_to_guardrails(connection, cx);
    let cancel = Arc::new(AtomicBool::new(false));
    cx.global_mut::<Agents>()
        .in_flight
        .insert((connection, request.id), Arc::clone(&cancel));
    says(connection, doing(&request.method), cx);
    note_call(connection, cx);
    let began = std::time::Instant::now();
    cx.spawn(async move |cx| {
        let outcome = run(
            connection,
            &request.method,
            &request.params,
            Some(cancel),
            cx,
        )
        .await;
        let (outcome, audit_rec) = cx.update(|cx| {
            cx.global_mut::<Agents>()
                .in_flight
                .remove(&(connection, request.id));
            says(connection, "", cx);
            note_call(connection, cx);
            let outcome = outcome.map(|value| tell_woken(connection, value, cx));
            let audit_rec = super::audit::prepare(
                connection,
                &request.method,
                &request.params,
                &outcome,
                began.elapsed(),
                cx,
            );
            (outcome, audit_rec)
        });
        if let Some(rec) = audit_rec {
            let _ = off_main(cx, move || {
                super::audit::write_prepared(rec);
                Ok(())
            })
            .await;
        }
        drop(slow_guard);
        cx.update(|cx| super::reply(connection, request.id, outcome, cx));
    })
    .detach();
}

/// Marks the agent's Space as just used, so it is not taken for idle
/// (`crate::browser::idle`). Every tool call starts and ends here.
fn note_call(connection: u64, cx: &mut App) {
    if let Some((window, Some(space_id))) = workspace_of(connection, cx) {
        window
            .update(cx, |this, _, _| this.note_agent_call(space_id))
            .ok();
    }
}

/// Handles a touch call from [`super::fast_router::FastRouter`],
/// refreshing `last_call` and syncing `paused` state without blocking the fast reply.
pub(super) fn touch_call_from_fast_router(connection: u64, cx: &mut App) {
    if let Some(agents) = cx.try_global::<Agents>() {
        agents.fast_router.clear_touch_pending(connection);
    }
    note_call(connection, cx);
    let (window, space_id) = cx
        .try_global::<Agents>()
        .and_then(|agents| agents.agents.get(&connection))
        .map(|agent| (agent.window, agent.space_id))
        .unwrap_or((None, None));
    if let Some(window) = window {
        if let Ok(Some((_, paused))) =
            window.update(cx, |this, _, _| this.agent_status_for(space_id))
        {
            if let Some(agents) = cx.try_global::<Agents>() {
                agents.fast_router.set_paused(connection, paused);
            }
        }
    }
}

/// Tells the agent, once, of the tabs its call found asleep and loaded
/// afresh: its refs there are stale, and whatever the page held in memory
/// (JS state, typed text, scroll) is gone.
fn tell_woken(connection: u64, mut value: Value, cx: &mut App) -> Value {
    let agents = cx.global_mut::<Agents>();
    agents.fast_router.set_woke_pending(connection, false);
    let woke = agents
        .agents
        .get_mut(&connection)
        .map(|agent| std::mem::take(&mut agent.woke))
        .unwrap_or_default();
    if woke.is_empty() || !value.is_object() {
        return value;
    }
    let names: Vec<String> = woke.iter().map(|tab| tab_name(*tab)).collect();
    let note = format!(
        " [{} had been put to sleep and was reloaded: refs from before are stale and \
         in-page state is gone. Take a new snapshot.]",
        names.join(", ")
    );
    match value.get_mut("text") {
        Some(Value::String(text)) => text.push_str(&note),
        _ => value["text"] = Value::String(note.trim_start().to_string()),
    }
    if !value.get("receipt").is_some_and(Value::is_object) {
        value["receipt"] = json!({});
    }
    value["receipt"]["woke_from_sleep"] = json!(names);
    value
}

/// What an agent is told that is no longer on the list: it disconnected, or
/// the person turned agents off, which hangs up on every agent.
pub(super) fn gone() -> Error {
    Error::new(
        code::STOPPED,
        "You are no longer connected: the person turned agents off, or your connection \
         ended. Tell them you have stopped.",
    )
}

/// Whether an agent may act now, checked as each call starts, as it finds
/// its page, and again after any wait, right before anything is done to a
/// page: it is still connected, its window is its own, and the space it is
/// in still lets it in. The [`Live`] it gives is checked once more on the
/// way to the page.
fn may_act(connection: u64, cx: &mut App) -> Result<Live, Error> {
    refuse_if_stopped(connection, cx)?;
    let agent = cx.global::<Agents>().agents.get(&connection);
    agent.map(|agent| agent.live.clone()).ok_or_else(gone)
}

fn cancelled_error() -> Error {
    Error::new(code::REFUSED, "Cancelled.")
}

pub(super) fn check_cancel(cancel: Option<&Arc<AtomicBool>>) -> Result<(), Error> {
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

/// [`may_act`], from a call's task, attaching any per-request cancel flag.
fn acting(
    connection: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Live, Error> {
    check_cancel(cancel)?;
    let live = cx.update(|cx| may_act(connection, cx))?;
    let live = match cancel {
        Some(flag) => live.with_cancel(Arc::clone(flag)),
        None => live,
    };
    live.check()?;
    Ok(live)
}

/// [`acting`], right before something is done to `tab`: which must also
/// still be in the agent's window, and still on the web, whatever it was
/// when the call began.
fn acting_on(
    connection: u64,
    tab: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Live, Error> {
    let live = acting(connection, cancel, cx)?;
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let address = window
        .update(cx, |this, _, cx| {
            this.agent_tab(space_id, Some(tab))
                .and_then(|tab| this.agent_tab_address(space_id, tab, cx))
        })
        .map_err(|_| no_window())?
        .ok_or_else(no_tab)?;
    cx.update(|cx| guardrails_of(connection, cx))
        .check_page(&address)?;
    Ok(live)
}

/// The guardrails `connection` declared with `open`, if any.
fn guardrails_of(connection: u64, cx: &App) -> Guardrails {
    cx.global::<Agents>()
        .agents
        .get(&connection)
        .map(|agent| agent.scope.clone())
        .unwrap_or_default()
}

/// Takes on the guardrails `open` asked for: see [`Guardrails::adopt`].
fn adopt_guardrails(
    connection: u64,
    requested: Option<Guardrails>,
    cx: &mut App,
) -> Result<Guardrails, Error> {
    let agents = cx.global_mut::<Agents>();
    let agent = agents.agents.get_mut(&connection).ok_or_else(gone)?;
    agent.scope = agent.scope.adopt(requested)?;
    let scope = agent.scope.clone();
    agents.fast_router.set_scope(connection, scope.clone());
    Ok(scope)
}

/// Takes on the guardrails of persistent task `task_id`, if it has any, so
/// that claiming it again does not get out of them.
fn inherit_task_guardrails(connection: u64, task_id: &str, cx: &mut App) -> Result<(), Error> {
    let agents = cx.global::<Agents>();
    let Some(task) = agents.tasks.get(task_id) else {
        return Ok(());
    };
    let owned_by_another = task
        .owner_connection
        .is_some_and(|other| other != connection && agents.agents.contains_key(&other));
    if owned_by_another || task.scope.is_unrestricted() {
        return Ok(());
    }
    let scope = task.scope.clone();
    adopt_guardrails(connection, Some(scope), cx).map(|_| ())
}

/// Gives the agent's persistent task, if it has one, its guardrails.
fn sync_task_guardrails(connection: u64, cx: &mut App) {
    let agents = cx.global_mut::<Agents>();
    let Some(agent) = agents.agents.get(&connection) else {
        return;
    };
    let (task_id, scope) = (agent.task_id.clone(), agent.scope.clone());
    if let Some(task) = task_id.and_then(|tid| agents.tasks.get_mut(&tid)) {
        task.scope = scope;
    }
}

/// Holds the agent's tabs to its `allowed_domains` in the browser itself,
/// so a link, script or redirect does not take them elsewhere between calls.
fn hold_to_guardrails(connection: u64, cx: &mut App) {
    let Some(agent) = cx.global::<Agents>().agents.get(&connection) else {
        return;
    };
    let (window, space_id) = (agent.window, agent.space_id);
    let allowed = agent.scope.allowed_domains.clone();
    let blocked = crate::agent::policy::effective_blocked_domains(&crate::settings::current());
    if let Some(window) = window {
        window
            .update(cx, |this, _, cx| {
                this.agent_hold_to_domains(space_id, allowed.as_ref(), &blocked, cx)
            })
            .ok();
    }
}

/// Refuses a call the agent's guardrails rule out: one that acts while it is
/// read-only, or one that sends a page outside its `allowed_domains`. `open`
/// checks its address itself, once it has taken on what it declares.
fn check_guardrails(guardrails: &Guardrails, method: &str, params: &Value) -> Result<(), Error> {
    if method == "open" || guardrails.is_unrestricted() {
        return Ok(());
    }
    guardrails.check_call(method, params)?;
    let target = match method {
        "navigate" if params.get("action").and_then(Value::as_str).is_none() => {
            web_address(params).ok()
        }
        "fetch" => {
            if let Some(url) = params
                .get("url")
                .and_then(Value::as_str)
                .and_then(absolute_fetch_address)
            {
                guardrails.check_address(&url, "`fetch`")?;
            }
            if let Some(requests) = params.get("requests").and_then(Value::as_array) {
                for req in requests {
                    if let Some(url) = req
                        .get("url")
                        .and_then(Value::as_str)
                        .and_then(absolute_fetch_address)
                    {
                        guardrails.check_address(&url, "`fetch`")?;
                    }
                }
            }
            return Ok(());
        }
        "cdp" => params
            .pointer("/params/url")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    };
    match target {
        Some(url) => guardrails.check_address(&url, &format!("`{method}`")),
        None => Ok(()),
    }
}

/// The address `fetch` is given, when it names where it goes rather than a
/// path on the page's own site. A scheme without a host, such as
/// `http:evil.net`, counts, and is refused for want of a host.
fn absolute_fetch_address(url: &str) -> Option<String> {
    let url = url.trim();
    if url.starts_with("//") {
        return Some(format!("https:{url}"));
    }
    let before_path = url.split(['/', '?', '#']).next().unwrap_or_default();
    before_path.contains(':').then(|| url.to_string())
}

/// Refuses an agent whose workspace the person has taken over, with the button
/// or Esc there, until they hand it back; one whose space/window they closed,
/// for good; and one that is no longer on the list at all.
struct WorkspaceSnapshot {
    window: Option<WindowHandle<BrowserWindow>>,
    space_id: Option<u64>,
    claimed_user_space: bool,
    task_id: Option<String>,
}

fn reset_agent_workspace(
    connection: u64,
    rotate_live: bool,
    stop: bool,
    cx: &mut App,
) -> Option<WorkspaceSnapshot> {
    let agents = cx.global_mut::<Agents>();
    if stop {
        agents.fast_router.set_stopped(connection, true);
    } else {
        agents.fast_router.set_paused(connection, false);
    }
    agents.fast_router.clear_tabs(connection);
    let agent = agents.agents.get_mut(&connection)?;
    let state = WorkspaceSnapshot {
        window: agent.window,
        space_id: agent.space_id,
        claimed_user_space: agent.claimed_user_space,
        task_id: agent.task_id.take(),
    };
    if stop {
        agent.stopped = true;
    }
    agent.window = None;
    agent.space_id = None;
    agent.claimed_user_space = false;
    lock_refs(&agent.refs).clear();
    if rotate_live {
        agent.live.end();
        agent.live = Live::new();
        let new_live = agent.live.clone();
        agents.fast_router.set_live(connection, new_live);
    }
    Some(state)
}

fn set_agent_workspace(
    connection: u64,
    window: WindowHandle<BrowserWindow>,
    space_id: Option<u64>,
    claimed_user_space: bool,
    task_id: Option<String>,
    cx: &mut App,
) {
    let agents = cx.global_mut::<Agents>();
    agents.fast_router.set_paused(connection, false);
    agents.fast_router.clear_tabs(connection);
    if let Some(agent) = agents.agents.get_mut(&connection) {
        agent.window = Some(window);
        agent.space_id = space_id;
        agent.claimed_user_space = claimed_user_space;
        if let Some(tid) = task_id {
            agent.task_id = Some(tid);
        }
        lock_refs(&agent.refs).clear();
    }
}

fn refuse_if_stopped(connection: u64, cx: &mut App) -> Result<(), Error> {
    refuse_if_stopped_or_closed(connection, false, cx)
}

fn refuse_if_stopped_or_closed(
    connection: u64,
    allow_paused: bool,
    cx: &mut App,
) -> Result<(), Error> {
    let Some(agent) = cx.global::<Agents>().agents.get(&connection) else {
        return Err(gone());
    };
    let closed = || {
        Error::new(
            code::STOPPED,
            "The person closed your agent space, which stops you. Tell them you have stopped. \
             You can do nothing more in Orbit in this session.",
        )
    };
    if agent.stopped {
        return Err(closed());
    }
    let Some(window) = agent.window else {
        return Ok(());
    };
    let space_id = agent.space_id;
    let claimed = agent.claimed_user_space;
    match window.update(cx, |this, _, _| this.agent_status_for(space_id)) {
        Ok(Some((false, _))) | Ok(None) | Err(_) if claimed => {
            reset_agent_workspace(connection, false, true, cx);
            Err(Error::new(
                code::STOPPED,
                "The person disconnected you from their space, which stops you.",
            ))
        }
        Ok(Some((_, false))) => {
            cx.global::<Agents>()
                .fast_router
                .set_paused(connection, false);
            Ok(())
        }
        Ok(Some((_, true))) if allow_paused => {
            cx.global::<Agents>()
                .fast_router
                .set_paused(connection, true);
            Ok(())
        }
        Ok(Some((_, true))) => {
            cx.global::<Agents>()
                .fast_router
                .set_paused(connection, true);
            Err(Error::new(
                code::PAUSED,
                "The person has taken over your workspace and is using it. Tell them what you were \
                 doing, and wait until they hand it back. Then take a new snapshot before you go \
                 on: they may have changed the page.",
            ))
        }
        Ok(None) | Err(_) => {
            reset_agent_workspace(connection, false, true, cx);
            Err(closed())
        }
    }
}

fn tool_label(method: &str) -> Option<&'static str> {
    use crate::i18n::t;

    Some(match method {
        "open" | "navigate" => t("正在打开页面", "Opening a page"),
        "tabs" => t("正在查看标签页", "Checking tabs"),
        "close_tab" => t("正在关闭标签页", "Closing a tab"),
        "snapshot" | "read" => t("正在读取页面", "Reading the page"),
        "click" => t("正在点击", "Clicking"),
        "type" => t("正在输入", "Typing"),
        "press" => t("正在按键", "Pressing a key"),
        "scroll" => t("正在滚动", "Scrolling"),
        "select" => t("正在选择选项", "Choosing an option"),
        "hover" => t("正在指向元素", "Pointing"),
        "wait" => t("正在等待页面", "Waiting for the page"),
        "screenshot" => t("正在截取页面", "Taking a screenshot"),
        "batch" => t("正在执行步骤", "Running steps"),
        "eval" => t("正在运行脚本", "Running JavaScript"),
        "fetch" => t("正在获取网页", "Fetching a URL"),
        "console" => t("正在查看控制台", "Reading console"),
        "network" => t("正在查看网络", "Reading network log"),
        "dialog" => t("正在处理对话框", "Handling a dialog"),
        "switch_space" => t("正在切换空间", "Changing space"),
        "take_over" => t("正在接管窗口", "Taking over window"),
        "paste" => t("正在粘贴", "Pasting text"),
        "upload" => t("正在上传文件", "Uploading files"),
        "downloads" => t("正在管理下载", "Managing downloads"),
        "wait_for_download" => t("正在等待下载", "Awaiting download"),
        "mouse" => t("正在移动鼠标", "Moving the mouse"),
        "drag_and_drop" => t("正在拖放", "Dragging an item"),
        "hand_off" => t("正在交给你操作", "Handing over"),
        "wait_for_control" => t("正在等待你操作", "Waiting for you"),
        "cdp" => t("正在执行 CDP", "Running CDP"),
        "cookies" => t("正在管理 Cookie", "Managing cookies"),
        "pdf" => t("正在保存 PDF", "Saving PDF"),
        "set_audio_muted" => t("正在切换静音", "Toggling tab audio"),
        "task" => t("正在管理任务", "Managing tasks"),
        "release" => t("正在释放工作区", "Releasing workspace"),
        "space" => t("正在管理空间", "Managing spaces"),
        "split" => t("正在调整分屏", "Managing split view"),
        "pins" => t("正在管理置顶", "Managing pins"),
        "history" => t("正在查看历史", "Browsing history"),
        "extensions" => t("正在管理扩展", "Managing extensions"),
        _ => return None,
    })
}

/// The activity shown in the control pill during a longer call.
fn doing(method: &str) -> &'static str {
    tool_label(method).unwrap_or("Working")
}

/// Clear the activity with an empty string to restore the control status.
fn says(connection: u64, doing: impl Into<gpui::SharedString>, cx: &mut App) {
    let Some(agent) = cx.global::<Agents>().agents.get(&connection) else {
        return;
    };
    let (window, space_id) = (agent.window, agent.space_id);
    if let Some(window) = window {
        window
            .update(cx, |this, win, cx| {
                this.agent_does(space_id, doing, cx);
                this.sync_takeover_overlay(space_id, win, cx);
            })
            .ok();
    }
}

/// Sends the agent's cursor to a point of its page without blocking the call.
fn points(connection: u64, at: (f64, f64), clicks: bool, cx: &mut AsyncApp) {
    if let Some((window, space_id)) = cx.update(|cx| workspace_of(connection, cx)) {
        window
            .update(cx, |this, win, cx| {
                this.agent_points(space_id, at.0, at.1, clicks, cx);
                this.sync_takeover_overlay(space_id, win, cx);
                this.move_takeover_cursor(space_id, at.0 as f32, at.1 as f32, clicks, cx);
            })
            .ok();
    }
}

/// Whether `method` is a tool this file does.
pub fn does(method: &str) -> bool {
    tool_label(method).is_some()
}

/// Whether `method` with `params` hits a page and therefore hangs until
/// timeout if a JavaScript modal dialog is open on that tab.
fn hits_page_while_dialog_open(method: &str, params: &Value) -> bool {
    match method {
        "read" | "snapshot" | "click" | "type" | "press" | "scroll" | "select" | "hover"
        | "wait" | "screenshot" | "eval" | "fetch" | "paste" | "upload" | "mouse"
        | "drag_and_drop" | "pdf" | "navigate" => true,
        "cookies" => matches!(
            params.get("action").and_then(Value::as_str),
            Some("export_state" | "import_state")
        ),
        _ => false,
    }
}

/// Returns the DevTools target id of the tab `params` addresses if it already
/// has a live webview, without waiting for navigation or sleeping tabs.
fn live_target_for_call(connection: u64, params: &Value, cx: &mut AsyncApp) -> Option<String> {
    let named = named_tab(params).ok()?;
    let (window, space_id) = cx.update(|cx| workspace_of(connection, cx))?;
    window
        .update(cx, |this, _, cx| {
            let tab = this.agent_tab(space_id, named)?;
            this.agent_tab_target(tab, cx)
        })
        .ok()
        .flatten()
}

fn current_page_url_for_call(connection: u64, params: &Value, cx: &mut AsyncApp) -> Option<String> {
    let named = named_tab(params).ok()?;
    let (window, space_id) = cx.update(|cx| workspace_of(connection, cx))?;
    window
        .update(cx, |this, _, cx| {
            let tab = this.agent_tab(space_id, named)?;
            this.agent_tab_address(space_id, tab, cx)
        })
        .ok()
        .flatten()
        .filter(|url| !url.is_empty())
}

fn sanitize_json_strings(value: &mut Value, mode: crate::settings::AgentSecurityMode, nonce: &str) {
    match value {
        Value::String(s) => {
            *s = crate::agent::sanitizer::sanitize_page_output(s, mode, nonce, false);
        }
        Value::Array(arr) => {
            for item in arr {
                sanitize_json_strings(item, mode, nonce);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                sanitize_json_strings(v, mode, nonce);
            }
        }
        _ => {}
    }
}

async fn run(
    connection: u64,
    method: &str,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    // Here, not in `start`, so each of a batch's steps is checked too.
    let guardrails = cx.update(|cx| guardrails_of(connection, cx));
    check_guardrails(&guardrails, method, params)?;
    let settings = crate::settings::current();
    let current_page_url = current_page_url_for_call(connection, params, cx);
    match crate::agent::policy::evaluate_tool_call(
        &settings,
        method,
        params,
        current_page_url.as_deref(),
    ) {
        crate::agent::policy::PolicyDecision::Allow => {}
        crate::agent::policy::PolicyDecision::Deny { message, .. } => {
            return Err(Error::new(code::REFUSED, message));
        }
        crate::agent::policy::PolicyDecision::Confirm {
            summary, detail, ..
        } => {
            let target_window = cx.update(|cx| {
                workspace_of(connection, cx)
                    .or_else(|| crate::browser::frontmost_window(cx).map(|w| (w, None)))
            });
            let Some((window, space_id)) = target_window else {
                return Err(Error::new(
                    code::REFUSED,
                    "Approval required but no browser window is available.",
                ));
            };
            let (tx, rx) = futures::channel::oneshot::channel::<bool>();
            if window
                .update(cx, |bw, win, cx| {
                    bw.agent_request_approval(space_id, summary, detail, tx, win, cx);
                })
                .is_err()
            {
                return Err(Error::new(
                    code::REFUSED,
                    "Approval required but no browser window is available.",
                ));
            }
            let mut rx = rx.fuse();
            let mut timer = cx
                .background_executor()
                .timer(Duration::from_secs(60))
                .fuse();
            let approved = loop {
                if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                    break false;
                }
                let mut tick = cx
                    .background_executor()
                    .timer(Duration::from_millis(200))
                    .fuse();
                futures::select_biased! {
                    res = rx => break res.unwrap_or(false),
                    _ = timer => break false,
                    _ = tick => continue,
                }
            };
            if !approved {
                return Err(Error::new(
                    code::REFUSED,
                    "Action denied or approval timed out.",
                ));
            }
        }
    }
    if hits_page_while_dialog_open(method, params) {
        if let Some(target) = live_target_for_call(connection, params, cx) {
            refuse_while_dialog_open(&target)?;
        }
    }
    match method {
        "open" => open(connection, params, cancel, cx).await,
        "tabs" => tabs(connection, cx),
        "navigate" => navigate(connection, params, cancel, cx).await,
        "close_tab" => close_tab(connection, params, cx),
        "snapshot" => snapshot(connection, params, cancel, cx).await,
        "read" => read_page(connection, params, cancel, cx).await,
        "click" => click(connection, params, cancel, cx).await,
        "type" => type_text(connection, params, cancel, cx).await,
        "press" => press(connection, params, cancel, cx).await,
        "scroll" => scroll(connection, params, cancel, cx).await,
        "select" => select(connection, params, cancel, cx).await,
        "hover" => hover(connection, params, cancel, cx).await,
        "wait" => wait(connection, params, cancel, cx).await,
        "screenshot" => screenshot(connection, params, cancel, cx).await,
        "batch" => batch(connection, params, cancel, cx).await,
        "eval" => eval_js(connection, params, cancel, cx).await,
        "fetch" => fetch_url(connection, params, cancel, cx).await,
        "console" => console_tool(connection, params, cancel, cx).await,
        "network" => network_tool(connection, params, cancel, cx).await,
        "dialog" => dialog_tool(connection, params, cancel, cx).await,
        "switch_space" => switch_space(connection, params, cancel, cx).await,
        "take_over" => take_over(connection, params, cancel, cx).await,
        "paste" => paste(connection, params, cancel, cx).await,
        "upload" => upload(connection, params, cancel, cx).await,
        "downloads" => downloads_tool(connection, params, cancel.as_ref(), cx),
        "wait_for_download" => wait_for_download(connection, params, cancel, cx).await,
        "mouse" => mouse_tool(connection, params, cancel, cx).await,
        "drag_and_drop" => drag_and_drop_tool(connection, params, cancel, cx).await,
        "hand_off" => hand_off(connection, params, cx).await,
        "wait_for_control" => wait_for_control(connection, params, cancel, cx).await,
        "cdp" => cdp_tool(connection, params, cancel, cx).await,
        "cookies" => cookies_tool(connection, params, cancel, cx).await,
        "pdf" => pdf_tool(connection, params, cancel, cx).await,
        "set_audio_muted" => set_audio_muted_tool(connection, params, cancel, cx).await,
        "task" => task_tool(connection, params, cx).await,
        "release" => release(connection, params, cx),
        "space" => super::native_tools::space(connection, params, cancel.as_ref(), cx),
        "split" => super::native_tools::split(connection, params, cancel.as_ref(), cx),
        "pins" => super::native_tools::pins(connection, params, cancel.as_ref(), cx),
        "history" => super::native_tools::history(connection, params, cancel.as_ref(), cx),
        "extensions" => super::native_tools::extensions(connection, params, cancel.as_ref(), cx),
        _ => Err(Error::new(code::UNKNOWN_METHOD, "There is no such tool.")),
    }
}

// The workspace (ephemeral Agent Space inside the host Orbit window, or
// borrowed / fallback window)

/// An agent's active `(window, space_id)`, if still open.
fn workspace_of(
    connection: u64,
    cx: &mut App,
) -> Option<(WindowHandle<BrowserWindow>, Option<u64>)> {
    let agent = cx.global::<Agents>().agents.get(&connection)?;
    let window = agent.window?;
    let space_id = agent.space_id;
    let alive = window
        .update(cx, |this, _, _| match space_id {
            Some(sid) => this.has_controlled_space(sid),
            None => true,
        })
        .ok()?;
    alive.then_some((window, space_id))
}

fn no_window() -> Error {
    Error::new(
        code::FAILED,
        "You have no workspace yet. Call `open` with an address first.",
    )
}

/// An agent's workspace: creates a task Space inside the existing normal Orbit
/// window, falling back to a standalone agent window only when no normal Orbit
/// window is open.
fn workspace_or_new(
    connection: u64,
    space_name: Option<String>,
    profile: Option<String>,
    cx: &mut App,
) -> Result<(WindowHandle<BrowserWindow>, Option<u64>), Error> {
    if let Some(ws) = workspace_of(connection, cx) {
        return Ok(ws);
    }
    let name = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .and_then(|agent| agent.name.clone())
        .unwrap_or_else(|| "An agent".to_string());
    if let Some(host) = crate::browser::frontmost_window(cx) {
        if let Ok(space_id) = host.update(cx, |this, _, cx| {
            this.create_task_space(
                connection,
                name.clone(),
                space_name.clone(),
                profile.clone(),
                cx,
            )
        }) {
            set_agent_workspace(connection, host, Some(space_id), false, None, cx);
            return Ok((host, Some(space_id)));
        }
    }
    if let Some(host) = crate::open_window(WindowStart::quiet_home(), cx) {
        if let Ok(space_id) = host.update(cx, |this, _, cx| {
            this.create_task_space(connection, name.clone(), space_name, profile, cx)
        }) {
            set_agent_workspace(connection, host, Some(space_id), false, None, cx);
            return Ok((host, Some(space_id)));
        }
    }
    let front = crate::browser::frontmost_window(cx).and_then(|front| {
        front
            .update(cx, |_, window, _| {
                crate::window_chrome::window_number(window)
            })
            .ok()
            .flatten()
    });
    let window = crate::open_window(WindowStart::agent(name), cx)
        .ok_or_else(|| Error::new(code::FAILED, "Orbit could not open a window for you."))?;
    window
        .update(cx, |this, _, _| this.set_agent_connection(connection))
        .ok();
    if !crate::settings::current().agents_quiet {
        window
            .update(cx, |_, window, cx| {
                crate::window_chrome::show_behind(window, front, cx)
            })
            .ok();
    }
    set_agent_workspace(connection, window, None, false, None, cx);
    Ok((window, None))
}

fn parse_release_keep(params: &Value) -> Result<Keep, Error> {
    match params.get("keep") {
        None | Some(Value::Null) => {
            if params.get("close").and_then(Value::as_bool) == Some(false) {
                Ok(Keep::All)
            } else {
                Ok(Keep::None)
            }
        }
        Some(Value::String(s)) if s.trim().eq_ignore_ascii_case("all") => Ok(Keep::All),
        Some(Value::String(other)) => Err(Error::new(
            code::BAD_REQUEST,
            format!("{other:?} is not valid for `keep`. Pass \"all\" or an array of tab ids."),
        )),
        Some(Value::Array(arr)) => {
            let mut ids = HashSet::new();
            for item in arr {
                let name = item.as_str().ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`keep` entries must be tab id strings such as \"t3\".",
                    )
                })?;
                ids.insert(parse_tab_id(name)?);
            }
            Ok(if ids.is_empty() {
                Keep::None
            } else {
                Keep::Tabs(ids)
            })
        }
        Some(_) => Err(Error::new(
            code::BAD_REQUEST,
            "`keep` must be \"all\" or an array of tab ids.",
        )),
    }
}

fn parse_release_present(params: &Value) -> Result<crate::browser::DeliverPresent, Error> {
    use crate::browser::DeliverPresent;
    match params.get("present") {
        None | Some(Value::Null) => Ok(DeliverPresent::Notify),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "notify" => Ok(DeliverPresent::Notify),
            "switch" => Ok(DeliverPresent::Switch),
            "silent" => Ok(DeliverPresent::Silent),
            other => Err(Error::new(
                code::BAD_REQUEST,
                format!(
                    "{other:?} is not valid for `present`. Pass \"notify\", \"switch\", or \"silent\"."
                ),
            )),
        },
        Some(_) => Err(Error::new(
            code::BAD_REQUEST,
            "`present` must be \"notify\", \"switch\", or \"silent\".",
        )),
    }
}

fn parse_release_name(params: &Value) -> Result<Option<String>, Error> {
    match params.get("name") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(_) => Err(Error::new(
            code::BAD_REQUEST,
            "`name` must be a string when provided.",
        )),
    }
}

fn present_label(present: crate::browser::DeliverPresent) -> &'static str {
    match present {
        crate::browser::DeliverPresent::Notify => "notify",
        crate::browser::DeliverPresent::Switch => "switch",
        crate::browser::DeliverPresent::Silent => "silent",
    }
}

fn format_release_text(claimed: bool, destroyed: bool, kept_tabs: &[u64]) -> String {
    if destroyed {
        return "Done. Space closed.".to_string();
    }
    if claimed {
        return if kept_tabs.is_empty() {
            "Done. Detached from space.".to_string()
        } else {
            let kept_str = kept_tabs
                .iter()
                .map(|id| tab_name(*id))
                .collect::<Vec<_>>()
                .join(", ");
            format!("Done. Detached from space (kept {kept_str}).")
        };
    }
    if kept_tabs.is_empty() {
        "Done. Space handed to the person.".to_string()
    } else {
        let kept_str = kept_tabs
            .iter()
            .map(|id| tab_name(*id))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Done. Space handed to the person (kept {kept_str}).")
    }
}

fn release(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let keep = parse_release_keep(params)?;
    let present = parse_release_present(params)?;
    let name = parse_release_name(params)?;
    let deliver = crate::browser::DeliverOptions { name, present };
    let claimed = cx.update(|cx| {
        cx.global::<Agents>()
            .agents
            .get(&connection)
            .is_some_and(|agent| agent.claimed_user_space)
    });
    let Some((window, space_id)) = cx.update(|cx| workspace_of(connection, cx)) else {
        return Ok(json!({
            "text": "Done.",
            "closed": false,
            "destroyed": false,
            "detached": false,
            "delivered": false,
            "kept_tabs": [],
            "closed_tabs": [],
        }));
    };
    if let Some(sid) = space_id {
        if !claimed {
            let paused = match window.update(cx, |this, _, _| this.agent_is_paused(Some(sid))) {
                Ok(paused) => paused,
                Err(_) => {
                    return Ok(json!({
                        "text": "Done.",
                        "closed": false,
                        "destroyed": false,
                        "detached": false,
                        "delivered": false,
                        "kept_tabs": [],
                        "closed_tabs": [],
                    }));
                }
            };
            if paused {
                return Err(Error::new(
                    code::PAUSED,
                    "The person has taken over your workspace and is using it. Tell them what you \
                     were doing, and wait until they hand it back.",
                ));
            }
        }
        cx.update(|cx| {
            if let Some(WorkspaceSnapshot {
                task_id: Some(tid), ..
            }) = reset_agent_workspace(connection, true, false, cx)
            {
                cx.global_mut::<Agents>().tasks.remove(&tid);
            }
        });
        let outcome = window
            .update(cx, |this, win, cx| {
                this.finish_agent_space_with_options(sid, keep, deliver, false, win, cx)
            })
            .unwrap_or(FinishOutcome {
                destroyed: false,
                closed_tabs: Vec::new(),
                kept_tabs: Vec::new(),
            });
        let delivered = !outcome.destroyed && !claimed;
        let space_name = if outcome.destroyed {
            None
        } else {
            window
                .update(cx, |this, _, _| {
                    this.agent_space_info(sid).and_then(|info| {
                        info.get("name").and_then(Value::as_str).map(str::to_string)
                    })
                })
                .ok()
                .flatten()
        };
        let text = format_release_text(claimed, outcome.destroyed, &outcome.kept_tabs);
        return Ok(json!({
            "text": text,
            "space_id": sid.to_string(),
            "space_name": space_name,
            "closed": outcome.destroyed,
            "destroyed": outcome.destroyed,
            "detached": !outcome.destroyed,
            "delivered": delivered,
            "present": delivered.then_some(present_label(present)),
            "kept_tabs": outcome.kept_tabs.iter().map(|id| tab_name(*id)).collect::<Vec<_>>(),
            "closed_tabs": outcome.closed_tabs.iter().map(|id| tab_name(*id)).collect::<Vec<_>>(),
        }));
    }
    // Fallback standalone agent window.
    if matches!(keep, Keep::All) {
        return Ok(json!({
            "text": "Done.",
            "closed": false,
            "destroyed": false,
            "detached": true,
            "kept_tabs": [],
            "closed_tabs": [],
        }));
    }
    let paused = match window.update(cx, |this, _, _| this.agent_is_paused(None)) {
        Ok(paused) => paused,
        Err(_) => {
            return Ok(json!({
                "text": "Done.",
                "closed": false,
                "destroyed": false,
                "detached": false,
                "kept_tabs": [],
                "closed_tabs": [],
            }));
        }
    };
    if paused {
        return Err(Error::new(
            code::PAUSED,
            "The person has taken over your workspace and is using it. Tell them what you were \
             doing, and wait until they hand it back.",
        ));
    }
    cx.update(|cx| {
        reset_agent_workspace(connection, true, false, cx);
    });
    window
        .update(cx, |this, win, cx| this.agent_close_window(win, cx))
        .ok();
    Ok(json!({
        "text": "Done. Agent window closed.",
        "closed": true,
        "destroyed": true,
        "detached": false,
        "kept_tabs": [],
        "closed_tabs": [],
    }))
}

#[derive(Debug, PartialEq, Eq)]
struct TakeOverParams {
    reason: String,
    space_filter: Option<String>,
    window_number: Option<isize>,
    tab_id: Option<u64>,
}

fn parse_window_id(name: &str) -> Result<isize, Error> {
    let trimmed = name.trim();
    let digits = trimmed
        .strip_prefix('w')
        .or_else(|| trimmed.strip_prefix('W'))
        .unwrap_or(trimmed);
    digits
        .parse::<isize>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                format!("{name:?} is not a window id. `spaces` lists open windows, such as w1."),
            )
        })
}

fn parse_take_over_params(params: &Value) -> Result<TakeOverParams, Error> {
    let reason: String = params
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect();
    if reason.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`reason` is required: explain in a sentence why you want to take over the window.",
        ));
    }
    let space_id = params
        .get("space_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let space = params
        .get("space")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let window_number = params
        .get("window_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_window_id)
        .transpose()?;
    let tab_id = params
        .get("tab_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_tab_id)
        .transpose()?;
    Ok(TakeOverParams {
        reason,
        space_filter: space_id.or(space),
        window_number,
        tab_id,
    })
}

fn find_human_window(
    space_filter: Option<&str>,
    window_number_filter: Option<isize>,
    caller_connection: Option<u64>,
    cx: &mut App,
) -> Option<(WindowHandle<BrowserWindow>, u64, String, Option<String>)> {
    let allow_private = crate::agent::policy::allow_private_windows(&crate::settings::current());
    cx.window_stack()
        .unwrap_or_else(|| cx.windows())
        .into_iter()
        .filter_map(|window| window.downcast::<BrowserWindow>())
        .find_map(|window| {
            window
                .update(cx, |this, win, _| {
                    if !allow_private && this.is_private() {
                        return None;
                    }
                    let win_num = crate::window_chrome::window_number(win);
                    if let Some(target_num) = window_number_filter {
                        if win_num != Some(target_num) {
                            return None;
                        }
                    }
                    let (space_id, space_name) =
                        this.can_claim_space(space_filter, caller_connection)?;
                    let win_id = win_num.map(|n| format!("w{n}"));
                    Some((window, space_id, space_name, win_id))
                })
                .ok()
                .flatten()
        })
}

/// Cleanly releases any existing workspace owned by `connection` before
/// claiming or switching to another space.
fn detach_current_workspace(connection: u64, cx: &mut App) {
    let Some(WorkspaceSnapshot {
        window,
        space_id,
        claimed_user_space,
        task_id,
    }) = reset_agent_workspace(connection, true, false, cx)
    else {
        return;
    };
    if claimed_user_space {
        if let (Some(win), Some(sid)) = (window, space_id) {
            super::teardown_agent_space(win, sid, Keep::All, false, cx);
        }
        return;
    }

    if let Some(tid) = task_id {
        let task_info = {
            let agents = cx.global_mut::<Agents>();
            agents.tasks.get_mut(&tid).map(|task| {
                task.owner_connection = None;
                if task.state == TaskState::Active {
                    task.state = TaskState::Detached;
                }
                (task.window, task.space_id)
            })
        };
        if let Some((win, sid)) = task_info {
            win.update(cx, |this, _, cx| {
                this.agent_detach_task_space(sid, cx);
            })
            .ok();
        }
        return;
    }

    if let Some(win) = window {
        if let Some(sid) = space_id {
            super::teardown_agent_space(win, sid, Keep::None, false, cx);
        } else {
            win.update(cx, |this, win, cx| this.agent_close_window(win, cx))
                .ok();
        }
    }
}

fn take_over_not_found_error(
    space_filter: Option<&str>,
    window_number_filter: Option<isize>,
) -> Error {
    let message = match (space_filter, window_number_filter) {
        (Some(wanted), Some(win_num)) => format!(
            "No eligible open browser space was found matching {wanted:?} in window w{win_num}. Spaces already used by an agent cannot be taken over."
        ),
        (Some(wanted), None) => format!(
            "No eligible open browser space was found matching {wanted:?}. Spaces already used by an agent cannot be taken over."
        ),
        (None, Some(win_num)) => format!(
            "No eligible open browser space was found in window w{win_num}. Spaces already used by an agent cannot be taken over."
        ),
        (None, None) => "No eligible open browser space was found. Spaces already used by an agent cannot be taken over."
            .to_string(),
    };
    Error::new(code::FAILED, message)
}

fn format_take_over_response(
    space_name: &str,
    space_id: u64,
    window_id: Option<String>,
    tabs: &[(u64, String, String, bool, bool)],
    windowed: bool,
) -> Value {
    let mut lines = vec![format!(
        "Attached to the person's window in {space_name} ({} tab{}). Tabs you act on here are \
         signed in as the person is. Call `release` when done to detach without closing their \
         window.",
        tabs.len(),
        if tabs.len() == 1 { "" } else { "s" }
    )];
    for (id, title, url, loading, showing) in tabs {
        let mut marks = Vec::new();
        if *showing {
            marks.push("showing");
        }
        if *loading {
            marks.push("loading");
        }
        let marks = if marks.is_empty() {
            String::new()
        } else {
            format!(" ({})", marks.join(", "))
        };
        let display_title = if title.is_empty() {
            "(no title)"
        } else {
            title.as_str()
        };
        lines.push(format!(
            "- {}{marks}: {display_title} — {url}",
            tab_name(*id),
        ));
    }
    let tab_list: Vec<Value> = tabs
        .iter()
        .map(|(id, title, url, loading, showing)| {
            json!({
                "id": tab_name(*id),
                "title": title,
                "url": url,
                "loading": loading,
                "showing": showing,
            })
        })
        .collect();
    let mut response = json!({
        "text": lines.join("\n"),
        "space": space_name,
        "space_id": space_id.to_string(),
        "tabs": tab_list,
        "windowed": windowed,
    });
    if let Some(wid) = window_id {
        response["window_id"] = Value::String(wid);
    }
    response
}

async fn take_over(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let parsed = parse_take_over_params(params)?;
    let _ = parsed.reason;
    let space_filter = parsed.space_filter;
    let window_number_filter = parsed.window_number;
    let target_tab_id = parsed.tab_id;
    let (prev_window, prev_space_id, prev_claimed, agent_name) = cx.update(|cx| {
        let agent = cx
            .global::<Agents>()
            .agents
            .get(&connection)
            .ok_or_else(gone)?;
        Ok::<_, Error>((
            agent.window,
            agent.space_id,
            agent.claimed_user_space,
            agent.name.clone().unwrap_or_else(|| "An agent".to_string()),
        ))
    })?;
    let (window, space_id, space_name, window_id) = cx
        .update(|cx| {
            find_human_window(
                space_filter.as_deref(),
                window_number_filter,
                Some(connection),
                cx,
            )
        })
        .ok_or_else(|| take_over_not_found_error(space_filter.as_deref(), window_number_filter))?;
    if let Some(tab_id) = target_tab_id {
        let has_tab = window
            .update(cx, |this, _, _| this.space_has_tab(space_id, tab_id))
            .map_err(|_| Error::new(code::FAILED, "The browser window was closed."))?;
        if !has_tab {
            return Err(Error::new(
                code::BAD_REQUEST,
                format!(
                    "Tab {} was not found in space {space_name}.",
                    tab_name(tab_id)
                ),
            ));
        }
    }
    acting(connection, cancel.as_ref(), cx)?;
    let already_same_claimed =
        prev_claimed && prev_window == Some(window) && prev_space_id == Some(space_id);
    if !already_same_claimed {
        if prev_claimed || prev_window.is_some() {
            cx.update(|cx| detach_current_workspace(connection, cx));
        }
        let claimed = window
            .update(cx, |this, _, cx| {
                this.claim_space(space_id, connection, agent_name, cx)
            })
            .map_err(|_| Error::new(code::FAILED, "The browser window was closed."))?;
        if !claimed {
            return Err(Error::new(
                code::FAILED,
                format!("Could not claim space {space_name}; it may already be in use or closed."),
            ));
        }
        cx.update(|cx| {
            let agents = cx.global_mut::<Agents>();
            agents.fast_router.clear_tabs(connection);
            if let Some(agent) = agents.agents.get_mut(&connection) {
                agent.window = Some(window);
                agent.space_id = Some(space_id);
                agent.claimed_user_space = true;
                lock_refs(&agent.refs).clear();
            }
        });
    }
    let (tabs, windowed) = window
        .update(cx, |this, win, cx| {
            if let Some(tab_id) = target_tab_id {
                this.agent_page(Some(space_id), tab_id, win, cx);
            }
            this.sync_takeover_overlay(Some(space_id), win, cx);
            let tabs: Vec<(u64, String, String, bool, bool)> = this
                .agent_tabs(Some(space_id), cx)
                .into_iter()
                .map(|t| (t.id, t.title, t.url, t.loading, t.showing))
                .collect();
            (tabs, this.agent_window_is_windowed(cx))
        })
        .map_err(|_| Error::new(code::FAILED, "The browser window was closed."))?;
    Ok(format_take_over_response(
        &space_name,
        space_id,
        window_id,
        &tabs,
        windowed,
    ))
}

// Spaces

fn resolve_switch_space_target(
    wanted: &str,
    load_spaces: impl FnOnce() -> Vec<crate::prefs::SavedSpace>,
) -> Result<Option<crate::prefs::SavedSpace>, Error> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`space` is the name or id of a space from `spaces`.",
        ));
    }
    if wanted.eq_ignore_ascii_case("agents") {
        return Ok(None);
    }
    load_spaces()
        .into_iter()
        .find(|space| {
            space.id.to_string() == wanted || space.name.trim().eq_ignore_ascii_case(wanted)
        })
        .map(Some)
        .ok_or_else(|| {
            Error::new(
                code::REFUSED,
                format!("There is no space called {wanted:?}. `spaces` lists them."),
            )
        })
}

enum WindowSpaceLookup {
    Claimable {
        window: WindowHandle<BrowserWindow>,
        space_id: u64,
        space_name: String,
    },
    Busy {
        space_name: String,
    },
    NotFound,
}

fn find_switch_space_in_windows(
    wanted: &str,
    caller_connection: u64,
    cx: &mut App,
) -> WindowSpaceLookup {
    let allow_private = crate::agent::policy::allow_private_windows(&crate::settings::current());
    let mut busy: Option<String> = None;
    let windows = cx.window_stack().unwrap_or_else(|| cx.windows());
    for window in windows
        .into_iter()
        .filter_map(|w| w.downcast::<BrowserWindow>())
    {
        let Ok(check) = window.update(cx, |this, _, _| {
            if !allow_private && this.is_private() {
                return Ok(None);
            }
            this.check_switch_space_target(wanted, caller_connection)
                .into_claim_result()
        }) else {
            continue;
        };
        match check {
            Ok(Some((space_id, space_name))) => {
                return WindowSpaceLookup::Claimable {
                    window,
                    space_id,
                    space_name,
                };
            }
            Err(space_name) => {
                if busy.is_none() {
                    busy = Some(space_name);
                }
            }
            Ok(None) => {}
        }
    }
    match busy {
        Some(space_name) => WindowSpaceLookup::Busy { space_name },
        None => WindowSpaceLookup::NotFound,
    }
}

enum SwitchOutcome {
    Agents {
        window: WindowHandle<BrowserWindow>,
        space_id: Option<u64>,
    },
    UserSpace {
        window: WindowHandle<BrowserWindow>,
        window_space_id: Option<u64>,
        space_id: u64,
        space_name: String,
    },
}

fn attach_space_for_connection(
    connection: u64,
    wanted: &str,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<SwitchOutcome, Error> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`space` is the name or id of a space from `spaces`.",
        ));
    }

    if wanted.eq_ignore_ascii_case("agents") {
        cx.update(|cx| {
            let claimed = cx
                .global::<Agents>()
                .agents
                .get(&connection)
                .is_some_and(|agent| agent.claimed_user_space);
            if claimed {
                detach_current_workspace(connection, cx);
            }
        });
        let (window, space_id) = cx.update(|cx| {
            workspace_or_new(
                connection,
                Some("Agents".to_string()),
                Some("agents".to_string()),
                cx,
            )
        })?;
        let changed = window
            .update(cx, |this, window, cx| {
                this.agent_enters(space_id, None, window, cx)
            })
            .map_err(|_| no_window())?;
        cx.update(|cx| {
            let agents = cx.global_mut::<Agents>();
            agents.fast_router.clear_tabs(connection);
            agents.fast_router.set_space_name(connection, None);
            if changed {
                if let Some(agent) = agents.agents.get_mut(&connection) {
                    lock_refs(&agent.refs).clear();
                }
            }
        });
        return Ok(SwitchOutcome::Agents { window, space_id });
    }

    match cx.update(|cx| find_switch_space_in_windows(wanted, connection, cx)) {
        WindowSpaceLookup::Busy { space_name } => {
            return Err(Error::new(
                code::FAILED,
                format!("Space {space_name} is currently in use by another agent."),
            ));
        }
        WindowSpaceLookup::Claimable {
            window,
            space_id,
            space_name,
        } => {
            acting(connection, cancel, cx)?;
            let (prev_window, prev_space_id, prev_claimed, agent_name) = cx.update(|cx| {
                let agent = cx
                    .global::<Agents>()
                    .agents
                    .get(&connection)
                    .ok_or_else(gone)?;
                Ok::<_, Error>((
                    agent.window,
                    agent.space_id,
                    agent.claimed_user_space,
                    agent.name.clone().unwrap_or_else(|| "An agent".to_string()),
                ))
            })?;
            let already_same_claimed =
                prev_claimed && prev_window == Some(window) && prev_space_id == Some(space_id);
            if !already_same_claimed {
                if prev_claimed || prev_window.is_some() {
                    cx.update(|cx| detach_current_workspace(connection, cx));
                }
                let claimed = window
                    .update(cx, |this, _, cx| {
                        this.claim_space(space_id, connection, agent_name, cx)
                    })
                    .map_err(|_| no_window())?;
                if !claimed {
                    return Err(Error::new(
                        code::FAILED,
                        format!(
                            "Could not claim space {space_name}; it may already be in use or closed."
                        ),
                    ));
                }
                cx.update(|cx| {
                    let agents = cx.global_mut::<Agents>();
                    agents.fast_router.set_paused(connection, false);
                    agents.fast_router.clear_tabs(connection);
                    agents
                        .fast_router
                        .set_space_name(connection, Some(space_name.clone()));
                    if let Some(agent) = agents.agents.get_mut(&connection) {
                        agent.window = Some(window);
                        agent.space_id = Some(space_id);
                        agent.claimed_user_space = true;
                        lock_refs(&agent.refs).clear();
                    }
                    hold_to_guardrails(connection, cx);
                });
            }
            window
                .update(cx, |this, win, cx| {
                    this.sync_takeover_overlay(Some(space_id), win, cx)
                })
                .ok();
            return Ok(SwitchOutcome::UserSpace {
                window,
                window_space_id: Some(space_id),
                space_id,
                space_name,
            });
        }
        WindowSpaceLookup::NotFound => {}
    }

    let Some(saved) = resolve_switch_space_target(wanted, || crate::prefs::spaces().0)? else {
        unreachable!("`agents` case handled above");
    };
    acting(connection, cancel, cx)?;
    cx.update(|cx| {
        let claimed = cx
            .global::<Agents>()
            .agents
            .get(&connection)
            .is_some_and(|agent| agent.claimed_user_space);
        if claimed {
            detach_current_workspace(connection, cx);
        }
    });
    let (window, space_id) = cx.update(|cx| {
        workspace_or_new(
            connection,
            Some(saved.name.clone()),
            saved.profile.clone(),
            cx,
        )
    })?;
    let changed = window
        .update(cx, |this, window, cx| {
            this.agent_enters(space_id, Some(&saved), window, cx)
        })
        .map_err(|_| no_window())?;
    cx.update(|cx| {
        let agents = cx.global_mut::<Agents>();
        agents.fast_router.clear_tabs(connection);
        agents
            .fast_router
            .set_space_name(connection, Some(saved.name.clone()));
        if changed {
            if let Some(agent) = agents.agents.get_mut(&connection) {
                lock_refs(&agent.refs).clear();
            }
        }
    });
    Ok(SwitchOutcome::UserSpace {
        window,
        window_space_id: space_id,
        space_id: saved.id,
        space_name: saved.name,
    })
}

/// Moves an agent's window into one of the person's spaces, or back to the
/// Agents space.
async fn switch_space(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let wanted = params
        .get("space")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match attach_space_for_connection(connection, wanted, cancel.as_ref(), cx)? {
        SwitchOutcome::Agents { .. } => Ok(json!({
            "text": "Your workspace is back in the Agents space, signed in nowhere.",
            "current": "agents",
        })),
        SwitchOutcome::UserSpace {
            space_id,
            space_name,
            ..
        } => Ok(json!({
            "text": format!(
                "Your workspace is now in {space_name}. Tabs you open from here are placed in {space_name} and signed in as the person is there."
            ),
            "current": space_id.to_string(),
            "space_id": space_id.to_string(),
            "space": space_name,
        })),
    }
}

// Tabs

pub(super) fn tab_name(tab: u64) -> String {
    format!("t{tab}")
}

/// Parses a tab id string (`t14`, or `w1-t14` as the plan first had it) into
/// its numeric tab id.
pub(super) fn parse_tab_id(name: &str) -> Result<u64, Error> {
    let number = name
        .rsplit('t')
        .next()
        .and_then(|digits| digits.parse().ok());
    number.ok_or_else(|| {
        Error::new(
            code::BAD_REQUEST,
            format!("{name:?} is not a tab id. `tabs` lists yours, such as t3."),
        )
    })
}

/// The tab a call names, as a number: `t14`, or `w1-t14` as the plan first
/// had it.
pub(super) fn named_tab(params: &Value) -> Result<Option<u64>, Error> {
    let Some(name) = params.get("tab").and_then(Value::as_str) else {
        return Ok(None);
    };
    parse_tab_id(name).map(Some)
}

fn no_tab() -> Error {
    Error::new(
        code::FAILED,
        "There is no such tab in your window. `tabs` lists the ones you have.",
    )
}

/// Normalizes an address an agent may open, preserving explicit URL schemes
/// and defaulting bare hostnames to `http://` (localhost) or `https://`.
fn web_address(params: &Value) -> Result<String, Error> {
    let given = params
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if given.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`url` is the address to open.",
        ));
    }
    let scheme = given
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    let has_scheme = given.contains("://")
        || matches!(
            scheme.as_deref(),
            Some(
                "about"
                    | "data"
                    | "javascript"
                    | "file"
                    | "blob"
                    | "view-source"
                    | "orbit"
                    | "chrome"
                    | "chrome-extension"
                    | "devtools"
            )
        );
    let url = if has_scheme {
        given.to_string()
    } else if given.starts_with("localhost") || given.starts_with("127.0.0.1") {
        // A server on this Mac seldom has a certificate.
        format!("http://{given}")
    } else {
        format!("https://{given}")
    };
    Ok(url)
}

fn parse_profile_mode(params: &Value) -> Result<Option<AgentProfileMode>, Error> {
    let Some(mode_str) = params
        .get("profile_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    match mode_str {
        "ephemeral" => Ok(Some(AgentProfileMode::Ephemeral)),
        "persistent" => Ok(Some(AgentProfileMode::Persistent)),
        "clone_space" => {
            let src_id = match params.get("source_space_id") {
                Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
                Some(v) => v.as_u64(),
                None => None,
            }
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    "`source_space_id` is required when `profile_mode` is \"clone_space\".",
                )
            })?;
            Ok(Some(AgentProfileMode::CloneSpace(src_id)))
        }
        other => Err(Error::new(
            code::BAD_REQUEST,
            format!(
                "{other:?} is not valid for `profile_mode`. Use \"ephemeral\", \"persistent\", \
                 or \"clone_space\"."
            ),
        )),
    }
}

fn attach_or_create_persistent_task(
    connection: u64,
    task_id: &str,
    label: Option<String>,
    profile: Option<String>,
    cx: &mut App,
) -> Result<(WindowHandle<BrowserWindow>, Option<u64>), Error> {
    let already_mine = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .is_some_and(|a| a.task_id.as_deref() == Some(task_id));
    if already_mine {
        if let Some(ws) = workspace_of(connection, cx) {
            return Ok(ws);
        }
    }
    let existing = cx.global::<Agents>().tasks.get(task_id).cloned();
    if let Some(task) = existing {
        if let Some(other) = task.owner_connection {
            if other != connection && cx.global::<Agents>().agents.contains_key(&other) {
                return Err(Error::new(
                    code::FAILED,
                    format!("Task {task_id:?} is currently owned by another active connection."),
                ));
            }
        }
        let still_open = task
            .window
            .read(cx)
            .ok()
            .is_some_and(|w| w.has_controlled_space(task.space_id));
        if still_open {
            detach_current_workspace(connection, cx);
            let agent_name = cx
                .global::<Agents>()
                .agents
                .get(&connection)
                .and_then(|a| a.name.clone())
                .unwrap_or_else(|| "An agent".to_string());
            let reclaimed = task
                .window
                .update(cx, |this, _, cx| {
                    this.agent_reclaim_task_space(task.space_id, connection, agent_name, cx)
                })
                .unwrap_or(false);
            if reclaimed {
                let agents = cx.global_mut::<Agents>();
                if let Some(t) = agents.tasks.get_mut(task_id) {
                    t.owner_connection = Some(connection);
                    t.state = TaskState::Active;
                    t.hand_off_reason = None;
                }
                agents.fast_router.clear_tabs(connection);
                if let Some(agent) = agents.agents.get_mut(&connection) {
                    agent.window = Some(task.window);
                    agent.space_id = Some(task.space_id);
                    agent.claimed_user_space = false;
                    agent.task_id = Some(task_id.to_string());
                    lock_refs(&agent.refs).clear();
                }
                return Ok((task.window, Some(task.space_id)));
            }
        }
        cx.global_mut::<Agents>().tasks.remove(task_id);
    }

    detach_current_workspace(connection, cx);
    let task_label = label.unwrap_or_else(|| task_id.to_string());
    let (window, space_id) = workspace_or_new(connection, Some(task_label.clone()), profile, cx)?;
    if let Some(sid) = space_id {
        let scope = guardrails_of(connection, cx);
        let agents = cx.global_mut::<Agents>();
        agents.tasks.insert(PersistentTask {
            task_id: task_id.to_string(),
            label: task_label,
            window,
            space_id: sid,
            state: TaskState::Active,
            owner_connection: Some(connection),
            hand_off_reason: None,
            scope,
        });
        if let Some(agent) = agents.agents.get_mut(&connection) {
            agent.task_id = Some(task_id.to_string());
        }
    }
    Ok((window, space_id))
}

fn parse_open_space_arg(params: &Value) -> Result<Option<String>, Error> {
    match params.get("space") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Err(Error::new(code::BAD_REQUEST, "`space` must not be empty."))
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(Value::Number(n)) => n.as_u64().map(|id| Some(id.to_string())).ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`space` must be a non-empty string or non-negative integer.",
            )
        }),
        _ => Err(Error::new(
            code::BAD_REQUEST,
            "`space` must be a non-empty string or non-negative integer.",
        )),
    }
}

fn validate_open_space_combination(
    space: Option<&str>,
    task_id: Option<&str>,
    profile: Option<&str>,
    has_profile_mode: bool,
) -> Result<(), Error> {
    let Some(space) = space else {
        return Ok(());
    };
    if task_id.is_some() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`space` and `task_id` cannot be combined.",
        ));
    }
    if !space.trim().eq_ignore_ascii_case("agents") && (profile.is_some() || has_profile_mode) {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`profile` and `profile_mode` cannot be combined with an existing user `space`.",
        ));
    }
    Ok(())
}

async fn open(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let url = web_address(params)?;
    let requested = Guardrails::requested(params)?;
    let new_tab = params
        .get("new_tab")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let space_arg = parse_open_space_arg(params)?;
    let space_name = params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut profile = params
        .get("profile")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let task_id = params
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let profile_mode = parse_profile_mode(params)?;
    validate_open_space_combination(
        space_arg.as_deref(),
        task_id.as_deref(),
        profile.as_deref(),
        profile_mode.is_some(),
    )?;
    if profile.is_none()
        && profile_mode.is_none()
        && space_arg
            .as_deref()
            .is_none_or(|s| s.eq_ignore_ascii_case("agents"))
        && crate::settings::current().agent_security_mode
            == crate::settings::AgentSecurityMode::Strict
    {
        profile = Some("ephemeral".to_string());
    }

    // Guardrails are taken on before anything opens, and kept even if this
    // address is refused.
    let guardrails = cx.update(|cx| {
        adopt_guardrails(connection, requested, cx)?;
        if let Some(tid) = task_id.as_deref() {
            inherit_task_guardrails(connection, tid, cx)?;
        }
        Ok::<_, Error>(guardrails_of(connection, cx))
    })?;
    guardrails.check_address(&url, "`open`")?;

    let (window, space_id) = if let Some(space_wanted) = space_arg.as_deref() {
        match attach_space_for_connection(connection, space_wanted, cancel.as_ref(), cx)? {
            SwitchOutcome::Agents { window, space_id } => (window, space_id),
            SwitchOutcome::UserSpace {
                window,
                window_space_id,
                ..
            } => (window, window_space_id),
        }
    } else {
        cx.update(|cx| match task_id.as_deref() {
            Some(tid) => attach_or_create_persistent_task(connection, tid, space_name, profile, cx),
            None => workspace_or_new(connection, space_name, profile, cx),
        })?
    };
    // Before its first tab is made, so that tab starts out held.
    cx.update(|cx| {
        sync_task_guardrails(connection, cx);
        hold_to_guardrails(connection, cx);
    });

    let picked_profile_mode = profile_mode.is_some();
    if let (Some(mode), Some(sid)) = (profile_mode, space_id) {
        window
            .update(cx, |this, _, cx| {
                this.agent_set_space_profile_mode(sid, mode, cx)
            })
            .map_err(|_| no_window())?
            .map_err(failed)?;
    }

    // Agents repeat their opening line in every script; opening an address
    // one of their tabs already shows would only pile up duplicates.
    let plain = params.get("new_tab").is_none()
        && space_arg.is_none()
        && task_id.is_none()
        && params.get("profile").is_none()
        && !picked_profile_mode;
    let showing = if plain {
        window
            .update(cx, |this, _, cx| this.agent_tabs(space_id, cx))
            .map_err(|_| no_window())?
            .into_iter()
            .find(|listed| same_address(&listed.url, &url))
    } else {
        None
    };

    let (tab, loaded, did) = if let Some(listed) = showing {
        (listed.id, !listed.loading, "Already open in")
    } else {
        // In the tab showing, what was there before is another document.
        let before = match new_tab {
            true => None,
            false => current_document(connection, cancel.as_ref(), cx).await,
        };
        acting(connection, cancel.as_ref(), cx)?;
        let tab = window
            .update(cx, |this, window, cx| {
                this.agent_open(space_id, &url, new_tab, window, cx)
            })
            .map_err(|_| no_window())?
            .ok_or_else(no_window)?;
        forget_refs(connection, tab, cx);
        let loaded = match arrive(connection, tab, before, cancel.as_ref(), cx).await {
            Ok(loaded) => loaded,
            Err(error) => {
                // A tab made for a page that could not be had is no use to keep.
                if new_tab {
                    window
                        .update(cx, |this, window, cx| {
                            this.agent_close(space_id, tab, window, cx)
                        })
                        .ok();
                }
                forget_refs(connection, tab, cx);
                return Err(error);
            }
        };
        (tab, loaded, "Opened")
    };
    let mut opened = describe_tab(window, space_id, tab, did, loaded, cx)?;
    if did != "Opened" {
        opened["reused"] = Value::Bool(true);
    }
    if let Some(sid) = space_id {
        opened["space_id"] = Value::String(sid.to_string());
    }
    if !guardrails.is_unrestricted() {
        opened["guardrails"] = Value::String(guardrails.describe());
    }
    // Most opens are followed by a look at the page; answering with it saves the agent a turn.
    let view = json!({ "tab": tab_name(tab) });
    for (wanted, key) in [
        (wants_snapshot(params), "snapshot"),
        (wants_read(params), "read"),
    ] {
        if !wanted || !loaded {
            continue;
        }
        let got = match key {
            "snapshot" => snapshot(connection, &view, cancel.clone(), cx).await?,
            _ => read_page(connection, &view, cancel.clone(), cx).await?,
        };
        let mut got_text = got["text"].as_str().unwrap_or_default().to_string();
        if key == "read" {
            got_text = clip_read(&got_text, OPEN_READ_MAX_CHARS);
            // What there is to act on, so a read needs no snapshot after it.
            if !wants_snapshot(params) {
                let acts = snapshot(connection, &view, cancel.clone(), cx).await?;
                got_text.push_str(&actionable_tail(acts["text"].as_str().unwrap_or_default()));
            }
        }
        let text = opened["text"].as_str().unwrap_or_default().to_string();
        opened["text"] = Value::String(format!("{text}\n\n{got_text}"));
        opened[key] = Value::String(got_text);
    }
    Ok(opened)
}

/// The most of a page's text `open` with `then_read` answers with: past it,
/// the agent is better served filtering the page in a script.
const OPEN_READ_MAX_CHARS: usize = 12_000;

/// The most of an interactive snapshot `then_read` adds after the text.
const OPEN_ACTS_MAX_BYTES: usize = 3_000;

/// `text` cut to `max` characters, saying how much was left out.
fn clip_read(text: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!(
        "{kept}\n… ({} more characters. Filter the page in a `script` with page.eval rather than reading it all.)",
        total - max
    )
}

/// The element lines of an interactive snapshot, headed for a read, or a
/// note on how many there are when they would not be short.
fn actionable_tail(snapshot_text: &str) -> String {
    let lines: Vec<&str> = snapshot_text
        .lines()
        .filter(|line| line.trim_start().starts_with("- "))
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let body = lines.join("\n");
    if body.len() <= OPEN_ACTS_MAX_BYTES {
        format!("\n\nTo click or type in (in a `script`: p.click(\"e1\")):\n{body}")
    } else {
        format!(
            "\n\n({} things to click or type in: take a `snapshot` to see them.)",
            lines.len()
        )
    }
}

async fn navigate(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let action = params.get("action").and_then(Value::as_str);
    let url = match action {
        None => Some(web_address(params)?),
        Some(_) => None,
    };
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let tab = ph.tab;
    let bridge = ph.bridge;
    let before = off_main(cx, move || document_baseline(&attach(&ph.target, ph.ffi)?))
        .await
        .ok();
    acting(connection, cancel.as_ref(), cx)?;
    let went = window
        .update(cx, |this, window, cx| {
            let go = match (action, url.as_deref()) {
                (Some("back"), _) => Go::Back,
                (Some("forward"), _) => Go::Forward,
                (Some("reload"), _) => Go::Reload,
                (None, Some(url)) => Go::To(url),
                _ => return None,
            };
            Some(this.agent_go(space_id, tab, go, window, cx))
        })
        .map_err(|_| no_window())?;
    match went {
        None => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`action` is back, forward or reload.",
            ));
        }
        Some(false) => return Err(no_tab()),
        Some(true) => {}
    }
    bridge.bump_dirty();
    forget_refs(connection, tab, cx);
    let loaded = arrive(connection, tab, before, cancel.as_ref(), cx).await?;
    bridge.bump_dirty();
    describe_tab(window, space_id, tab, "Now at", loaded, cx)
}

/// Where a tab was before it was sent somewhere: the document showing and
/// how many same-document navigations its main frame had made. [`arrive`]
/// waits for either to move.
struct DocumentBaseline {
    document: String,
    same_document_seq: u64,
}

/// Takes a [`DocumentBaseline`] of `page`. Call it before the navigation is
/// issued, so a fast same-document navigation is not missed.
fn document_baseline(page: &Page) -> Result<DocumentBaseline, Error> {
    let same_document_seq = page.same_document_seq();
    let document = page.document().map_err(failed)?;
    Ok(DocumentBaseline {
        document,
        same_document_seq,
    })
}

/// The document showing in the agent's tab, if it has a page to ask.
async fn current_document(
    connection: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Option<DocumentBaseline> {
    let ph = page_of(connection, &Value::Null, cancel, cx).await.ok()?;
    off_main(cx, move || document_baseline(&attach(&ph.target, ph.ffi)?))
        .await
        .ok()
}

/// Maps an error string from `Page::wait_cancellable` / `Page::wait_for_function`
/// into an `Error`, preserving `code::REFUSED` on cancellation.
fn wait_error(message: String) -> Error {
    if message.eq_ignore_ascii_case("cancelled.") || message == "Cancelled" {
        cancelled_error()
    } else {
        failed(message)
    }
}

/// Waits for a tab to have gone where it was sent and loaded: a document
/// other than `before`, if there was one (or a navigation within it), and
/// then that document complete.
/// Says whether it loaded in time.
async fn arrive(
    connection: u64,
    tab: u64,
    before: Option<DocumentBaseline>,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<bool, Error> {
    let params = json!({ "tab": tab_name(tab) });
    let ph = page_of(connection, &params, cancel, cx).await?;
    let cancel_bg = cancel.cloned();
    off_main(cx, move || {
        check_cancel(cancel_bg.as_ref())?;
        let page = attach(&ph.target, ph.ffi)?;
        let until = std::time::Instant::now() + LOAD;
        // Going back within a page changes no document, but does count as a
        // same-document navigation, which ends this wait as well. The 3 s cap
        // is only for a navigation that did nothing at all.
        if let Some(before) = before.as_ref() {
            page.wait_for_loader_change(
                &before.document,
                before.same_document_seq,
                Duration::from_secs(3),
                cancel_bg.as_ref(),
            )
            .map_err(wait_error)?;
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        let loaded = page
            .wait_cancellable_with_bridge(
                Wait::Arrival,
                "",
                left,
                cancel_bg.as_ref(),
                Some(&ph.bridge),
            )
            .map_err(wait_error)?;
        // Chromium shows a page of its own where one could not be had. That
        // is no page to act on: say why instead.
        if page
            .address()
            .is_ok_and(|address| address.starts_with("chrome-error://"))
        {
            let shown = page.read().unwrap_or_default();
            let why = shown
                .lines()
                .map(str::trim)
                .find(|line| line.starts_with("ERR_"))
                .unwrap_or("it could not be reached");
            return Err(failed(format!(
                "The page did not load: {why}. Check the address, or try again."
            )));
        }
        Ok(loaded)
    })
    .await
}

fn describe_tab(
    window: WindowHandle<BrowserWindow>,
    space_id: Option<u64>,
    tab: u64,
    did: &str,
    loaded: bool,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let tabs = window
        .update(cx, |this, _, cx| this.agent_tabs(space_id, cx))
        .map_err(|_| no_window())?;
    let found = tabs
        .iter()
        .find(|listed| listed.id == tab)
        .ok_or_else(no_tab)?;
    let title = if found.title.is_empty() {
        "(no title)"
    } else {
        &found.title
    };
    let mut text = format!("{did} {}: {title}\n{}", tab_name(tab), found.url);
    if !loaded {
        text.push_str("\nIt is still loading. `wait` for it before taking a snapshot.");
    }
    Ok(json!({ "text": text, "tab": tab_name(tab), "url": found.url, "loaded": loaded }))
}

fn tabs(connection: u64, cx: &mut AsyncApp) -> Result<Value, Error> {
    let Some((window, space_id)) = cx.update(|cx| workspace_of(connection, cx)) else {
        return Ok(json!({ "text": "You have no tabs yet. `open` an address.", "tabs": [] }));
    };
    let tabs = window
        .update(cx, |this, _, cx| this.agent_tabs(space_id, cx))
        .map_err(|_| no_window())?;
    if tabs.is_empty() {
        return Ok(json!({ "text": "You have no tabs yet. `open` an address.", "tabs": [] }));
    }
    let lines: Vec<String> = tabs
        .iter()
        .map(|tab| {
            let mut marks = Vec::new();
            if tab.showing {
                marks.push("showing");
            }
            if tab.loading {
                marks.push("loading");
            }
            let marks = match marks.is_empty() {
                true => String::new(),
                false => format!(" ({})", marks.join(", ")),
            };
            let title = if tab.title.is_empty() {
                "(no title)"
            } else {
                &tab.title
            };
            format!("- {}{marks}: {title} — {}", tab_name(tab.id), tab.url)
        })
        .collect();
    let listed: Vec<Value> = tabs
        .iter()
        .map(|tab| {
            json!({
                "id": tab_name(tab.id),
                "title": tab.title,
                "url": tab.url,
                "loading": tab.loading,
                "showing": tab.showing,
            })
        })
        .collect();
    Ok(json!({ "text": lines.join("\n"), "tabs": listed }))
}

fn close_tab(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let named = named_tab(params)?;
    let tab = window
        .update(cx, |this, _, _| this.agent_tab(space_id, named))
        .map_err(|_| no_window())?
        .ok_or_else(no_tab)?;
    // Closing lets go of its page too: one asleep is not woken just to go.
    let closed = window
        .update(cx, |this, window, cx| {
            this.agent_close(space_id, tab, window, cx).then_some(tab)
        })
        .map_err(|_| no_window())?
        .ok_or_else(no_tab)?;
    forget_refs(connection, closed, cx);
    Ok(json!({ "text": format!("Closed {}.", tab_name(closed)) }))
}

// Pages

struct PageHandle {
    tab: u64,
    target: String,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: Arc<RendererBridge>,
    webview: Entity<Webview>,
}

/// Determines whether `page_of` should update `FastRouter::active_tab`.
/// An explicit `tab` argument targeting a non-active tab must never silently
/// overwrite `active_tab` for subsequent unnamed hot-path calls.
fn fast_active_tab_update(
    named: Option<u64>,
    resolved_tab: u64,
    space_active_tab: Option<u64>,
) -> Option<u64> {
    if named.is_none() || space_active_tab == Some(resolved_tab) {
        Some(resolved_tab)
    } else {
        None
    }
}

/// The tab a call is about and its page's DevTools target, once the page
/// has one: a tab that was just opened, or was asleep, takes a moment.
async fn page_of(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<PageHandle, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let named = named_tab(params)?;
    for _ in 0..TARGET_TRIES {
        acting(connection, cancel, cx)?;
        let mut woke = None;
        let mut space_active_tab = None;
        let found = window
            .update(cx, |this, window, cx| {
                space_active_tab = this.agent_tab(space_id, None);
                let tab = this.agent_tab(space_id, named)?;
                woke = this.take_slept(tab).then_some(tab);
                let page = this.agent_page_bg(space_id, tab, window, cx);
                let resolved = page.and_then(|webview| {
                    let wv = webview.read(cx);
                    wv.mark_osr_active();
                    let target = wv.target_id()?;
                    let ffi = wv.devtools_ffi();
                    let bridge = wv.renderer_bridge();
                    Some(PageHandle {
                        tab,
                        target,
                        ffi,
                        bridge,
                        webview: webview.clone(),
                    })
                });
                Some(Ok(resolved))
            })
            .map_err(|_| no_window())?;
        if let Some(tab) = woke {
            cx.update(|cx| {
                let agents = cx.global_mut::<Agents>();
                agents.fast_router.set_woke_pending(connection, true);
                if let Some(agent) = agents.agents.get_mut(&connection) {
                    agent.woke.push(tab);
                }
            });
        }
        match found {
            None => return Err(no_tab()),
            Some(Err(refused)) => return Err(refused),
            Some(Ok(Some(handle))) => {
                cx.update(|cx| {
                    let agents = cx.global::<Agents>();
                    if let Some(ref ffi) = handle.ffi {
                        agents.fast_router.upsert_tab(
                            connection,
                            handle.tab,
                            handle.target.clone(),
                            Arc::clone(ffi),
                            Arc::clone(&handle.bridge),
                        );
                    }
                    if let Some(active) =
                        fast_active_tab_update(named, handle.tab, space_active_tab)
                    {
                        agents.fast_router.set_active_tab(connection, active);
                    }
                    if let Some(sid) = space_id {
                        let label = crate::browser::space_names(cx)
                            .into_iter()
                            .find(|(id, _)| *id == sid)
                            .map(|(_, l)| l)
                            .unwrap_or_else(|| format!("space:{sid}"));
                        agents.fast_router.set_space_name(connection, Some(label));
                    } else {
                        agents.fast_router.set_space_name(connection, None);
                    }
                });
                return Ok(handle);
            }
            Some(Ok(None)) => cx.background_executor().timer(TARGET_WAIT).await,
        }
    }
    Err(Error::new(
        code::FAILED,
        "The tab's page did not start. Close the tab and open the address again.",
    ))
}

/// Refuses a call that needs the page while a JavaScript dialog is open on
/// it: the page is frozen until `dialog` answers, so the call would only
/// time out.
fn refuse_while_dialog_open(target: &str) -> Result<(), Error> {
    match Page::cached_pending_dialog(target) {
        Some(dialog) => Err(Error::new(
            code::FAILED,
            replies::dialog_blocks_message(
                dialog["type"].as_str().unwrap_or_default(),
                dialog["message"].as_str().unwrap_or_default(),
            ),
        )),
        None => Ok(()),
    }
}

/// Runs the blocking part of a tool off the main thread.
async fn off_main<T: Send + 'static>(
    cx: &mut AsyncApp,
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    cx.background_executor().spawn(async move { work() }).await
}

/// Attaches to a page, for one call.
fn attach(target: &str, ffi: Option<Arc<DevToolsFfi>>) -> Result<Page, Error> {
    Page::attach_with_ffi(target, ffi).map_err(failed)
}

/// Attaches to a page to do something in it, just before it is done, if the
/// call is still live (see [`acting_on`] for the rest).
fn attach_to_act(target: &str, ffi: Option<Arc<DevToolsFfi>>, live: &Live) -> Result<Page, Error> {
    live.check()?;
    let page = attach(target, ffi)?;
    live.check()?;
    Ok(page)
}

pub(super) fn failed(message: impl Into<String>) -> Error {
    Error::new(code::FAILED, message.into())
}

pub(super) fn bad_request(message: impl Into<String>) -> Error {
    Error::new(code::BAD_REQUEST, message.into())
}

pub(super) fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, Error> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad_request(format!("`{key}` is required.")))
}

pub(super) fn opt_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn stale(name: &str) -> Error {
    Error::new(
        code::STALE_REF,
        format!("{name} is from a page that has changed since. Take a new snapshot."),
    )
}

fn trouble(trouble: Trouble) -> Error {
    match trouble {
        Trouble::Covered(cover) => Error::new(
            code::FAILED,
            format!(
                "Nothing was clicked: {cover} is on top of it. Deal with that first, such as \
                 by closing it, then take a new snapshot."
            ),
        ),
        Trouble::Gone => Error::new(
            code::STALE_REF,
            "That element is no longer on the page. Take a new snapshot.",
        ),
        Trouble::Failed(message) => failed(message),
    }
}

fn forget_refs(connection: u64, tab: u64, cx: &mut AsyncApp) {
    cx.update(|cx| {
        let agents = cx.global::<Agents>();
        agents.fast_router.remove_tab(connection, tab);
        if let Some(agent) = agents.agents.get(&connection) {
            lock_refs(&agent.refs).remove(&tab);
        }
    });
}

fn check_document(page: &Page, expected: &str, ref_name: &str) -> Result<(), Error> {
    let now = match page.cached_loader_id() {
        Some(id) => id,
        None => page.document().map_err(failed)?,
    };
    if now != expected {
        return Err(stale(ref_name));
    }
    Ok(())
}

fn forget_if_stale<T>(
    connection: u64,
    tab: u64,
    outcome: Result<T, Error>,
    cx: &mut AsyncApp,
) -> Result<T, Error> {
    if let Err(ref err) = outcome {
        if err.code == code::STALE_REF {
            forget_refs(connection, tab, cx);
        }
    }
    outcome
}

fn snapshot_space_tabs(connection: u64, cx: &mut AsyncApp) -> Vec<u64> {
    cx.update(|cx| {
        let Some((window, space_id)) = workspace_of(connection, cx) else {
            return Vec::new();
        };
        window
            .read(cx)
            .ok()
            .map(|this| this.agent_tab_ids(space_id))
            .unwrap_or_default()
    })
}

/// How an action's receipt learns whether the action opened a popup.
#[derive(Clone, Copy)]
enum PopupWatch {
    /// The action cannot open one.
    Never,
    /// It might, and nothing says so as it happens: look again after a pause.
    Linger,
    /// A counted popup request was observed; wait for its tab to appear.
    Arriving,
}

fn popup_watch_counted(bridge: &RendererBridge, before: u64) -> PopupWatch {
    if bridge.popup_requests() != before {
        PopupWatch::Arriving
    } else {
        PopupWatch::Never
    }
}

/// How long [`PopupWatch::Linger`] pauses before looking again.
const POPUP_LINGER: Duration = Duration::from_millis(50);
/// How long a counted popup request may take to show up as a tab. One that
/// was blocked or handed to another app never does, and costs this much.
const POPUP_ARRIVAL: Duration = Duration::from_millis(300);
/// How often to look for a counted popup's tab.
const POPUP_POLL: Duration = Duration::from_millis(5);

async fn collect_action_receipt(
    connection: u64,
    target: &str,
    before_tabs: &[u64],
    popup_watch: PopupWatch,
    cx: &mut AsyncApp,
) -> Option<(Value, String)> {
    let new_tabs = |cx: &mut AsyncApp| -> Vec<u64> {
        snapshot_space_tabs(connection, cx)
            .into_iter()
            .filter(|id| !before_tabs.contains(id))
            .collect()
    };
    let mut new_ids = new_tabs(cx);
    let mut dialog = Page::cached_pending_dialog(target);

    if new_ids.is_empty() && dialog.is_none() {
        match popup_watch {
            PopupWatch::Never => {}
            PopupWatch::Linger => {
                cx.background_executor().timer(POPUP_LINGER).await;
                new_ids = new_tabs(cx);
                dialog = Page::cached_pending_dialog(target);
            }
            PopupWatch::Arriving => {
                let deadline = std::time::Instant::now() + POPUP_ARRIVAL;
                while new_ids.is_empty() && dialog.is_none() && std::time::Instant::now() < deadline
                {
                    cx.background_executor().timer(POPUP_POLL).await;
                    new_ids = new_tabs(cx);
                    dialog = Page::cached_pending_dialog(target);
                }
            }
        }
    }

    if new_ids.is_empty() && dialog.is_none() {
        return None;
    }

    let popups: Vec<Value> = if new_ids.is_empty() {
        Vec::new()
    } else {
        cx.update(|cx| {
            let Some((window, space_id)) = workspace_of(connection, cx) else {
                return Vec::new();
            };
            let listed = window
                .update(cx, |this, _, cx| this.agent_tabs(space_id, cx))
                .unwrap_or_default();
            new_ids
                .iter()
                .map(|id| {
                    if let Some(tab) = listed.iter().find(|t| t.id == *id) {
                        json!({
                            "id": tab_name(*id),
                            "url": tab.url,
                            "title": tab.title,
                        })
                    } else {
                        json!({
                            "id": tab_name(*id),
                            "url": "",
                            "title": "",
                        })
                    }
                })
                .collect()
        })
    };

    let mut note = String::new();
    if !popups.is_empty() {
        let ids: Vec<&str> = popups
            .iter()
            .filter_map(|p| p.get("id").and_then(Value::as_str))
            .collect();
        note.push_str(&format!(" Opened popup: {}.", ids.join(", ")));
    }
    if let Some(ref dlg) = dialog {
        let kind = dlg["type"].as_str().unwrap_or("dialog");
        let msg = dlg["message"].as_str().unwrap_or_default();
        note.push_str(&format!(
            " [Open {kind} dialog: {msg:?} — call `dialog` (in a script: `await page.dialog(true)` now, or `page.once(\"dialog\", d => d.accept())` before the action).]"
        ));
    }

    let receipt = json!({
        "popups": popups,
        "dialog": dialog,
    });
    Some((receipt, note))
}

/// Whether the caller asked for a snapshot appended to an action's reply.
fn wants_snapshot(params: &Value) -> bool {
    params
        .get("then_snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Whether a tab at `shown` is already at `wanted`, give or take a trailing slash.
fn same_address(shown: &str, wanted: &str) -> bool {
    shown.trim_end_matches('/') == wanted.trim_end_matches('/')
}

/// Whether the caller asked for the page's text appended to an `open` reply.
fn wants_read(params: &Value) -> bool {
    params
        .get("then_read")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// What `click` says it did. The nudge to take a snapshot is left out when
/// one is already attached (`then_snapshot`).
fn click_reply(name: &str, went: Option<&str>, snapshot_attached: bool) -> String {
    let mut text = format!("Clicked {name}.");
    if let Some(to) = went {
        text.push_str(&format!(" The page went to {to}."));
    }
    if !snapshot_attached {
        text.push_str(if went.is_some() {
            " Take a new snapshot."
        } else {
            " Take a new snapshot to see what changed."
        });
    }
    text
}

async fn with_optional_snapshot(
    connection: u64,
    tab: u64,
    params: &Value,
    mut text: String,
    receipt: Option<(Value, String)>,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let receipt_val = if let Some((val, note)) = receipt {
        text.push_str(&note);
        Some(val)
    } else {
        None
    };
    // An open dialog freezes the page; the receipt's note already says to
    // call `dialog`, so the snapshot waits for that.
    let dialog_open = receipt_val
        .as_ref()
        .is_some_and(|receipt| !receipt["dialog"].is_null());
    let mut out = if !wants_snapshot(params) || dialog_open {
        json!({ "text": text })
    } else {
        let snap = snapshot(connection, &json!({ "tab": tab_name(tab) }), cancel, cx).await?;
        let snap_text = snap["text"].as_str().unwrap_or_default();
        json!({
            "text": format!("{text}\n\n{snap_text}"),
            "snapshot": snap_text,
        })
    };
    if let Some(val) = receipt_val {
        out["receipt"] = val;
    }
    Ok(out)
}

struct ParsedSnapshotArgs {
    options: snapshot::Options,
    diff: bool,
    selector: Option<String>,
    scope: Scope,
    root_lookup: Option<(String, RefTarget, String)>,
    cache_key: SnapshotCacheKey,
}

pub(super) fn run_read_blocking(
    tab: u64,
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    live: &Live,
) -> Result<Value, Error> {
    let text = attach_to_act(target, ffi, live)?.read().map_err(failed)?;
    Ok(json!({ "text": text, "tab": tab_name(tab) }))
}

fn parse_snapshot_args_from_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    tab: u64,
    params: &Value,
) -> Result<ParsedSnapshotArgs, Error> {
    let interactive = params
        .get("interactive")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let compact = params
        .get("compact")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let fold_lists = params
        .get("fold_lists")
        .and_then(Value::as_bool)
        .unwrap_or(compact);
    let max_bytes = params
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|v| v.clamp(1024, 65536) as usize)
        .unwrap_or(65536);
    let diff = params.get("diff").and_then(Value::as_bool).unwrap_or(false);
    let selector = params
        .get("selector")
        .and_then(Value::as_str)
        .map(str::to_string);
    let root_ref = params
        .get("root")
        .and_then(Value::as_str)
        .map(|s| s.trim_start_matches('@').to_string());
    let scope = match params.get("scope").and_then(Value::as_str) {
        Some("viewport") => Scope::Viewport,
        Some("full") => Scope::Full,
        Some("subtree") => Scope::Subtree,
        None => {
            if root_ref.is_some() {
                Scope::Subtree
            } else {
                Scope::Viewport
            }
        }
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`scope` is viewport, full or subtree.",
            ));
        }
    };
    let root_lookup = match root_ref {
        Some(ref name) => {
            let known = {
                let map = lock_refs(refs);
                map.get(&tab).and_then(|r| {
                    let entry = r.nodes.get(name)?;
                    Some((r.document.clone(), entry.target.clone()))
                })
            };
            let Some((doc, ref_target)) = known else {
                return Err(Error::new(
                    code::STALE_REF,
                    format!(
                        "There is no ref {name} from your latest snapshot of this tab. Take a snapshot first."
                    ),
                ));
            };
            Some((doc, ref_target, name.clone()))
        }
        None => None,
    };
    if scope == Scope::Subtree && root_lookup.is_none() && selector.is_none() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`root` or `selector` is required when `scope` is \"subtree\".",
        ));
    }
    let options = snapshot::Options {
        interactive,
        compact,
        fold_lists,
        max_bytes,
        ..snapshot::Options::default()
    };
    let cache_key: SnapshotCacheKey = (
        interactive,
        scope,
        selector.clone(),
        root_ref,
        compact,
        fold_lists,
        max_bytes,
    );
    Ok(ParsedSnapshotArgs {
        options,
        diff,
        selector,
        scope,
        root_lookup,
        cache_key,
    })
}

fn try_snapshot_cache_hit_from_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    tab: u64,
    target: &str,
    epoch: u64,
    cache_key: &SnapshotCacheKey,
    diff: bool,
) -> Option<Value> {
    if epoch == 0 || Page::cached_pending_dialog(target).is_some() {
        return None;
    }
    let (heading, last_text, ref_count, folded) = {
        let map = lock_refs(refs);
        let refs = map.get(&tab)?;
        if refs.cached_epoch == epoch && refs.cached_key.as_ref() == Some(cache_key) {
            Some((
                refs.cached_heading.clone(),
                refs.last_texts.get(cache_key)?.clone(),
                refs.cached_ref_count,
                refs.cached_folded,
            ))
        } else {
            None
        }
    }?;
    let body = if diff {
        "(no changes since last snapshot)\n".to_string()
    } else {
        last_text
    };
    let mut out = json!({
        "text": format!("{heading}\n\n{body}"),
        "tab": tab_name(tab),
        "refs": ref_count,
    });
    if !diff && folded > 0 {
        out["folded"] = json!(folded);
    }
    Some(out)
}

struct SnapshotRefTables {
    nodes: HashMap<String, RefEntry>,
    node_to_ref: HashMap<i64, String>,
    renderer_refs: HashMap<(String, u32), String>,
}

fn build_snapshot_ref_tables(
    refs: &[snapshot::Ref],
    mut node_to_ref: HashMap<i64, String>,
    mut renderer_refs: HashMap<(String, u32), String>,
) -> SnapshotRefTables {
    let nodes: HashMap<String, RefEntry> = refs
        .iter()
        .map(|found| {
            let called = if found.name.is_empty() {
                format!("the {} {}", found.role, found.id)
            } else {
                format!("the {} \"{}\"", found.role, found.name)
            };
            let target = if let Some((ref frame_id, node_id)) = found.renderer_ref {
                renderer_refs.insert((frame_id.clone(), node_id), found.id.clone());
                RefTarget::Renderer {
                    frame_id: frame_id.clone(),
                    node_id,
                    frame_offset: found.frame_offset,
                }
            } else {
                node_to_ref.insert(found.node, found.id.clone());
                RefTarget::Cdp {
                    node: found.node,
                    child_session: found.session_id.clone(),
                }
            };
            (found.id.clone(), RefEntry { called, target })
        })
        .collect();
    SnapshotRefTables {
        nodes,
        node_to_ref,
        renderer_refs,
    }
}

struct PrevSnapshotState {
    document: String,
    cdp_map: HashMap<i64, String>,
    renderer_map: HashMap<(String, u32), String>,
    next_ref: usize,
    /// Text of the previous snapshot of the same view, if any.
    last_text: Option<String>,
}

struct SnapshotCaptureJob {
    target: String,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: Arc<RendererBridge>,
    live: Live,
    options: snapshot::Options,
    scope: Scope,
    selector: Option<String>,
    root_lookup: Option<(String, RefTarget, String)>,
    prev_state: Option<PrevSnapshotState>,
}

struct SnapshotCaptureOutcome {
    result: super::page::SnapshotResult,
    prev_cdp_map: Option<HashMap<i64, String>>,
    prev_renderer_map: Option<HashMap<(String, u32), String>>,
    prev_text: Option<String>,
    used_renderer: bool,
    cached_epoch: u64,
}

/// Rewords an empty interactive snapshot once the page is known to be
/// loaded, so a finished page is not described as still loading. Asks the page
/// only when the snapshot came back empty.
fn word_empty_snapshot(page: &Page, result: &mut super::page::SnapshotResult) {
    if result.snapshot.refs.is_empty() {
        snapshot::note_load_state(&mut result.snapshot, page.still_loading());
    }
}

fn capture_snapshot_off_main(job: SnapshotCaptureJob) -> Result<SnapshotCaptureOutcome, Error> {
    let root_renderer = job.root_lookup.as_ref().and_then(|(_, t, _)| match t {
        RefTarget::Renderer {
            frame_id, node_id, ..
        } => Some((frame_id.clone(), *node_id)),
        RefTarget::Cdp { .. } => None,
    });
    let root_cdp_node = job.root_lookup.as_ref().and_then(|(_, t, _)| match t {
        RefTarget::Cdp { node, .. } => Some(*node),
        RefTarget::Renderer { .. } => None,
    });
    let page = attach_to_act(&job.target, job.ffi, &job.live)?;
    if let Some((ref doc, _, ref rname)) = job.root_lookup {
        check_document(&page, doc, rname)?;
    }
    // Only wait for load if the event pump sees the document is still loading.
    if page.is_loading() {
        page.wait(Wait::Load, "", SNAPSHOT_LOAD).ok();
    }
    let current_doc = page.cached_loader_id().or_else(|| page.document().ok());
    let (prev_cdp_map, prev_renderer_map, next_ref_start, prev_text) = match job.prev_state {
        Some(prev) if current_doc.as_deref() == Some(prev.document.as_str()) => (
            Some(prev.cdp_map),
            Some(prev.renderer_map),
            prev.next_ref,
            prev.last_text,
        ),
        _ => (None, None, 1, None),
    };

    if root_cdp_node.is_none() {
        let mut epoch_before = job.bridge.dirty_epoch();
        if epoch_before == 0 {
            epoch_before = job.bridge.bump_dirty();
        }
        if let Ok(mut result) = page.snapshot_fast_with_options(
            &job.bridge,
            job.options,
            job.scope,
            job.selector.as_deref(),
            root_renderer,
            prev_renderer_map.as_ref(),
            next_ref_start,
        ) {
            word_empty_snapshot(&page, &mut result);
            let valid_epoch = if job.bridge.dirty_epoch() == epoch_before {
                epoch_before
            } else {
                0
            };
            return Ok(SnapshotCaptureOutcome {
                result,
                prev_cdp_map,
                prev_renderer_map,
                prev_text,
                used_renderer: true,
                cached_epoch: valid_epoch,
            });
        }
    }

    // Seamless CDP fallback when renderer context is not ready or root ref is CDP.
    page.wait(Wait::Load, "", SNAPSHOT_LOAD).ok();
    let mut result = page
        .snapshot_scoped_with_options(
            job.options,
            job.scope,
            job.selector.as_deref(),
            root_cdp_node,
            prev_cdp_map.as_ref(),
            next_ref_start,
        )
        .map_err(failed)?;
    word_empty_snapshot(&page, &mut result);
    Ok(SnapshotCaptureOutcome {
        result,
        prev_cdp_map,
        prev_renderer_map,
        prev_text,
        used_renderer: false,
        cached_epoch: 0,
    })
}

/// The page's visible text, as the `read` tool answers it.
async fn read_page(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    refuse_while_dialog_open(&ph.target)?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let mut val = off_main(cx, move || {
        run_read_blocking(ph.tab, &ph.target, ph.ffi, &live)
    })
    .await?;
    let nonce = cx.update(|cx| super::connection_nonce(connection, cx));
    let mode = crate::settings::current().agent_security_mode;
    if mode != crate::settings::AgentSecurityMode::Unrestricted {
        if let Some(text) = val.get("text").and_then(Value::as_str) {
            val["text"] = Value::String(crate::agent::sanitizer::sanitize_page_output(
                text, mode, &nonce, true,
            ));
        }
    }
    Ok(val)
}

async fn snapshot(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    refuse_while_dialog_open(&ph.target)?;
    let tab = ph.tab;
    let target = ph.target;
    let ffi = ph.ffi;
    let bridge = ph.bridge;
    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
    let refs = cx
        .update(|cx| {
            cx.global::<Agents>()
                .agents
                .get(&connection)
                .map(|agent| Arc::clone(&agent.refs))
        })
        .ok_or_else(gone)?;
    let params = params.clone();
    let mut val = off_main(cx, move || {
        run_snapshot_with_refs(&refs, tab, &target, ffi, bridge, &live, &params)
    })
    .await?;
    let nonce = cx.update(|cx| super::connection_nonce(connection, cx));
    let mode = crate::settings::current().agent_security_mode;
    if mode != crate::settings::AgentSecurityMode::Unrestricted {
        if let Some(text) = val.get("text").and_then(Value::as_str) {
            val["text"] = Value::String(crate::agent::sanitizer::sanitize_page_output(
                text, mode, &nonce, true,
            ));
        }
    }
    Ok(val)
}

pub(super) fn run_snapshot_with_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    tab: u64,
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: Arc<RendererBridge>,
    live: &Live,
    params: &Value,
) -> Result<Value, Error> {
    refuse_while_dialog_open(target)?;
    let args = parse_snapshot_args_from_refs(refs, tab, params)?;

    let epoch = bridge.dirty_epoch();
    if let Some(cached) =
        try_snapshot_cache_hit_from_refs(refs, tab, target, epoch, &args.cache_key, args.diff)
    {
        return Ok(cached);
    }

    let prev_state = {
        let map = lock_refs(refs);
        map.get(&tab).map(|r| PrevSnapshotState {
            document: r.document.clone(),
            cdp_map: r.node_to_ref.clone(),
            renderer_map: r.renderer_refs.clone(),
            next_ref: r.next_ref,
            last_text: r.last_texts.get(&args.cache_key).cloned(),
        })
    };

    let job = SnapshotCaptureJob {
        target: target.to_string(),
        ffi,
        bridge,
        live: live.clone(),
        options: args.options,
        scope: args.scope,
        selector: args.selector,
        root_lookup: args.root_lookup,
        prev_state,
    };
    let outcome = capture_snapshot_off_main(job);
    if let Err(ref err) = outcome {
        if err.code == code::STALE_REF {
            lock_refs(refs).remove(&tab);
        }
    }
    let captured = outcome?;

    let full_text = captured.result.snapshot.text;
    let body = if args.diff {
        captured
            .prev_text
            .as_deref()
            .map(|prev| snapshot::diff_snapshots(prev, &full_text))
            .unwrap_or_else(|| full_text.clone())
    } else {
        full_text.clone()
    };
    let cached_epoch = if captured.used_renderer {
        captured.cached_epoch
    } else {
        0
    };
    let heading = format!("{}\n{}", captured.result.title, captured.result.url);
    let (text, ref_count, folded) = commit_snapshot_refs(
        refs,
        tab,
        captured.result.document,
        heading,
        full_text,
        body,
        &captured.result.snapshot.refs,
        captured.result.next_ref,
        captured.result.snapshot.folded,
        captured.prev_cdp_map,
        captured.prev_renderer_map,
        args.cache_key,
        cached_epoch,
        captured.result.dialog.as_ref(),
    );
    let mut out = json!({
        "text": text,
        "tab": tab_name(tab),
        "refs": ref_count,
    });
    if folded > 0 {
        out["folded"] = json!(folded);
    }
    if let Some(dialog) = captured.result.dialog {
        out["dialog"] = dialog;
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn commit_snapshot_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    tab: u64,
    document: String,
    heading: String,
    full_text: String,
    body: String,
    snap_refs: &[snapshot::Ref],
    next_ref: usize,
    folded: usize,
    prev_cdp_map: Option<HashMap<i64, String>>,
    prev_renderer_map: Option<HashMap<(String, u32), String>>,
    cache_key: SnapshotCacheKey,
    cached_epoch: u64,
    dialog: Option<&Value>,
) -> (String, usize, usize) {
    let SnapshotRefTables {
        nodes,
        node_to_ref,
        renderer_refs,
    } = build_snapshot_ref_tables(
        snap_refs,
        prev_cdp_map.unwrap_or_default(),
        prev_renderer_map.unwrap_or_default(),
    );
    let ref_count = snap_refs.len();
    let fresh = TabRefs {
        document,
        nodes,
        node_to_ref,
        renderer_refs,
        next_ref,
        last_texts: HashMap::from([(cache_key.clone(), full_text)]),
        cached_epoch,
        cached_key: (cached_epoch > 0).then_some(cache_key),
        cached_heading: heading.clone(),
        cached_ref_count: ref_count,
        cached_folded: folded,
    };
    {
        let mut map = lock_refs(refs);
        let prev = map.remove(&tab);
        map.insert(tab, merge_tab_refs(prev, fresh));
    }
    let mut text = format!("{heading}\n\n{body}");
    if let Some(dlg) = dialog {
        let kind = dlg["type"].as_str().unwrap_or("dialog");
        let msg = dlg["message"].as_str().unwrap_or_default();
        text.push_str(&format!(
            "\n\n[Open {kind} dialog: {msg:?} — call `dialog` to accept or dismiss it.]"
        ));
    }
    (text, ref_count, folded)
}

struct ElementTarget {
    tab: u64,
    target: String,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: Arc<RendererBridge>,
    webview: Entity<Webview>,
    document: Option<String>,
    ref_target: RefTarget,
    called: String,
    ref_name: String,
}

/// Resolves a call's `ref` from `TabRefs` without a DevTools round-trip.
/// Callers verify `document` inside their own single `off_main` closure.
async fn element(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<ElementTarget, Error> {
    let name = params
        .get("ref")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`ref` is a ref from `snapshot`, such as e12.",
            )
        })?
        .trim_start_matches('@')
        .to_string();
    let ph = page_of(connection, params, cancel, cx).await?;
    refuse_while_dialog_open(&ph.target)?;
    let tab = ph.tab;
    let known = cx.update(|cx| {
        let agent = cx.global::<Agents>().agents.get(&connection)?;
        let refs = lock_refs(&agent.refs);
        let refs = refs.get(&tab)?;
        let entry = refs.nodes.get(&name)?;
        Some((
            refs.document.clone(),
            entry.target.clone(),
            entry.called.clone(),
        ))
    });
    let Some((document, ref_target, called)) = known else {
        return Err(Error::new(
            code::STALE_REF,
            format!(
                "There is no ref {name} from your latest snapshot of this tab. Take a snapshot first."
            ),
        ));
    };
    Ok(ElementTarget {
        tab,
        target: ph.target,
        ffi: ph.ffi,
        bridge: ph.bridge,
        webview: ph.webview,
        document: Some(document),
        ref_target,
        called,
        ref_name: name,
    })
}

fn format_ambiguous_locator_error(locator: &str, resp: &Value) -> Error {
    let count = resp["count"].as_u64().unwrap_or(0);
    let names: Vec<String> = resp["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let role = c["role"].as_str().unwrap_or("element");
            let name = c["name"].as_str().unwrap_or_default();
            if name.is_empty() {
                role.to_string()
            } else {
                format!("{role} \"{name}\"")
            }
        })
        .collect();
    let detail = if names.is_empty() {
        String::new()
    } else {
        format!(": {}", names.join(", "))
    };
    Error::new(
        code::FAILED,
        format!(
            "Ambiguous locator {locator:?}: matched {count} elements{detail}. \
             Pass `nth` or narrow the locator."
        ),
    )
}

fn interpret_renderer_locate_response(
    page: &Page,
    locator: &str,
    resp: &Value,
) -> Result<(RefTarget, String), Error> {
    if resp["ok"].as_bool() == Some(true) {
        let frame_id = resp["frame_id"].as_str().unwrap_or("main").to_string();
        let node_id = resp["node_id"]
            .as_u64()
            .ok_or_else(|| failed("Renderer locate returned no node_id."))?
            as u32;
        let ox = resp["frame_offset"]["x"].as_f64().unwrap_or(0.0);
        let oy = resp["frame_offset"]["y"].as_f64().unwrap_or(0.0);
        let role = resp["role"].as_str().unwrap_or("element");
        let name = resp["name"].as_str().unwrap_or_default();
        let called = if name.is_empty() {
            format!("the {role} matching {locator:?}")
        } else {
            format!("the {role} \"{name}\"")
        };
        return Ok((
            RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset: (ox, oy),
            },
            called,
        ));
    }
    match classify_locate_failure(locator, resp) {
        LocateFailure::NotFound(err) => {
            if let Ok(Some(node)) = page.locate_via_cdp_pierce(locator) {
                return Ok((
                    RefTarget::Cdp {
                        node,
                        child_session: None,
                    },
                    format!("the element matching {locator:?}"),
                ));
            }
            Err(err)
        }
        LocateFailure::Fatal(err) => Err(err),
    }
}

/// A renderer `locate` response that did not resolve to an element.
#[derive(Debug)]
enum LocateFailure {
    /// Nothing matched; the caller may still try the CDP pierce fallback.
    NotFound(Error),
    /// Ambiguous match, malformed locator, or a renderer exception.
    Fatal(Error),
}

/// Maps a non-`ok` renderer `locate` response to an agent error. Only the
/// renderer's explicit `invalid_locator` / `invalid_selector` codes are the
/// caller's fault; a renderer exception (`{ok:false, error}`) is reported as
/// a failure with its real message instead of being blamed on the locator.
fn classify_locate_failure(locator: &str, resp: &Value) -> LocateFailure {
    let message = resp["message"].as_str().map(str::to_string);
    match resp["code"].as_str() {
        Some("ambiguous") => LocateFailure::Fatal(format_ambiguous_locator_error(locator, resp)),
        Some("not_found") => LocateFailure::NotFound(failed(
            message.unwrap_or_else(|| format!("No element matched locator {locator:?}.")),
        )),
        Some("invalid_locator" | "invalid_selector") => LocateFailure::Fatal(Error::new(
            code::BAD_REQUEST,
            message.unwrap_or_else(|| format!("Invalid locator {locator:?}.")),
        )),
        _ => {
            let detail = resp["error"]
                .as_str()
                .map(str::to_string)
                .or(message)
                .unwrap_or_else(|| "unexpected renderer response".to_string());
            LocateFailure::Fatal(failed(format!(
                "Could not resolve locator {locator:?}: {detail}"
            )))
        }
    }
}

/// Resolves an element by either `ref` (from `snapshot`) or direct semantic
/// `locator` (`text=...`, `role:...`, `css:...`, `href:...`) with renderer-first
/// lookup and Closed Shadow DOM CDP pierce fallback.
async fn resolve_element(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<ElementTarget, Error> {
    if params
        .get("ref")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return element(connection, params, cancel, cx).await;
    }
    let locator = params
        .get("locator")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "Provide either `ref` (from `snapshot`, such as e12) or `locator`.",
            )
        })?
        .to_string();
    let nth =
        match params.get("nth") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| {
                Error::new(code::BAD_REQUEST, "`nth` must be a non-negative integer.")
            })? as usize),
        };
    let strict = params
        .get("strict")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let ph = page_of(connection, params, cancel, cx).await?;
    refuse_while_dialog_open(&ph.target)?;
    let tab = ph.tab;
    let target = ph.target.clone();
    let ffi = ph.ffi.clone();
    let bridge = Arc::clone(&ph.bridge);
    let live = acting_on(connection, tab, cancel, cx)?;
    let loc_bg = locator.clone();

    let (ref_target, called) = off_main(cx, move || {
        let page = attach_to_act(&target, ffi, &live)?;
        match page.locate_in_renderer(&bridge, &loc_bg, nth, strict) {
            Ok(resp) => interpret_renderer_locate_response(&page, &loc_bg, &resp),
            Err(err) => {
                if let Ok(Some(node)) = page.locate_via_cdp_pierce(&loc_bg) {
                    return Ok((
                        RefTarget::Cdp {
                            node,
                            child_session: None,
                        },
                        format!("the element matching {loc_bg:?}"),
                    ));
                }
                Err(trouble(err))
            }
        }
    })
    .await?;

    Ok(ElementTarget {
        tab,
        target: ph.target,
        ffi: ph.ffi,
        bridge: ph.bridge,
        webview: ph.webview,
        document: None,
        ref_target,
        called,
        ref_name: locator,
    })
}

fn parse_input_mode(params: &Value) -> Result<InputMode, Error> {
    match params.get("mode") {
        None | Some(Value::Null) => Ok(InputMode::Auto),
        Some(Value::String(s)) => match s.as_str() {
            "auto" => Ok(InputMode::Auto),
            "trusted" => Ok(InputMode::Trusted),
            "fast" => Ok(InputMode::Fast),
            _ => Err(Error::new(
                code::BAD_REQUEST,
                format!("{s:?} is not valid for `mode`. Use \"auto\", \"trusted\", or \"fast\"."),
            )),
        },
        Some(other) => Err(Error::new(
            code::BAD_REQUEST,
            format!("{other} is not valid for `mode`. Use \"auto\", \"trusted\", or \"fast\"."),
        )),
    }
}

struct ActionContext {
    tab: u64,
    called: String,
    target: String,
    bridge: Arc<RendererBridge>,
    before_tabs: Vec<u64>,
    before_popups: u64,
}

async fn run_element_action<T: Send + 'static>(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    use_resolve: bool,
    dirty: bool,
    cx: &mut AsyncApp,
    op: impl FnOnce(&Page, &ElementTarget) -> Result<T, Trouble> + Send + 'static,
) -> Result<(ActionContext, T), Error> {
    let el = if use_resolve {
        resolve_element(connection, params, cancel, cx).await?
    } else {
        element(connection, params, cancel, cx).await?
    };
    let tab = el.tab;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;
    let ctx = ActionContext {
        tab,
        called: el.called.clone(),
        target: el.target.clone(),
        bridge: Arc::clone(&el.bridge),
        before_tabs: snapshot_space_tabs(connection, cx),
        before_popups: el.bridge.popup_requests(),
    };
    let live = acting_on(connection, tab, cancel, cx)?;
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&el.target, el.ffi.clone(), &live)?;
        if let Some(ref doc) = el.document {
            check_document(&page, doc, &el.ref_name)?;
        }
        op(&page, &el).map_err(trouble)
    })
    .await;
    let val = forget_if_stale(connection, tab, outcome, cx)?;
    if dirty {
        ctx.bridge.bump_dirty();
    }
    Ok((ctx, val))
}

async fn run_tab_action<T: Send + 'static>(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
    op: impl FnOnce(&Page) -> Result<T, Error> + Send + 'static,
) -> Result<(ActionContext, T), Error> {
    let ph = page_of(connection, params, cancel, cx).await?;
    let tab = ph.tab;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;
    let ctx = ActionContext {
        tab,
        called: "what has the keyboard".to_string(),
        target: ph.target.clone(),
        bridge: Arc::clone(&ph.bridge),
        before_tabs: snapshot_space_tabs(connection, cx),
        before_popups: ph.bridge.popup_requests(),
    };
    let live = acting_on(connection, tab, cancel, cx)?;
    let val = off_main(cx, move || {
        let page = attach_to_act(&ph.target, ph.ffi, &live)?;
        op(&page)
    })
    .await?;
    ctx.bridge.bump_dirty();
    Ok((ctx, val))
}

async fn click(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let mode = parse_input_mode(params)?;
    let button = match opt_str(params, "button") {
        Some("right") => "right",
        Some("middle") => "middle",
        _ => "left",
    };
    let double = params
        .get("double")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = params
        .get("force")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (ctx, (x, y, went)) = run_element_action(
        connection,
        params,
        cancel.as_ref(),
        true,
        true,
        cx,
        move |page, el| match el.ref_target.clone() {
            RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            } => page.click_renderer_node(
                &el.bridge,
                &frame_id,
                node_id,
                frame_offset,
                button,
                double,
                force,
                mode,
            ),
            RefTarget::Cdp {
                node,
                child_session,
            } => page.click_node_in(child_session.as_deref(), node, button, double, force),
        },
    )
    .await?;
    points(connection, (x, y), true, cx);
    // A middle or right click opens tabs through `on_open_url_from_tab`,
    // which is not tied to the click's acknowledgement.
    let popup_watch = if button == "left" {
        popup_watch_counted(&ctx.bridge, ctx.before_popups)
    } else {
        PopupWatch::Linger
    };
    let receipt =
        collect_action_receipt(connection, &ctx.target, &ctx.before_tabs, popup_watch, cx).await;
    let text = click_reply(&ctx.called, went.as_deref(), wants_snapshot(params));
    with_optional_snapshot(connection, ctx.tab, params, text, receipt, cancel, cx).await
}

async fn type_text(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let mode = parse_input_mode(params)?;
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_request("`text` is what to type."))?
        .to_string();
    let clear = params
        .get("clear")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let submit = params
        .get("submit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_target = opt_str(params, "ref").is_some_and(|s| !s.trim().is_empty())
        || opt_str(params, "locator").is_some_and(|s| !s.trim().is_empty());
    let text_typed = text.clone();
    let (ctx, (at, went, readback)) = if has_target {
        run_element_action(
            connection,
            params,
            cancel.as_ref(),
            true,
            true,
            cx,
            move |page, el| match el.ref_target.clone() {
                RefTarget::Renderer {
                    frame_id,
                    node_id,
                    frame_offset,
                } => page.type_renderer_node(
                    &el.bridge,
                    &frame_id,
                    node_id,
                    frame_offset,
                    &text,
                    clear,
                    submit,
                    mode,
                ),
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page.type_into_in(child_session.as_deref(), Some(node), &text, clear, submit),
            },
        )
        .await?
    } else {
        run_tab_action(connection, params, cancel.as_ref(), cx, move |page| {
            page.type_into_in(None, None, &text, clear, submit)
                .map_err(trouble)
        })
        .await?
    };
    if let Some(at) = at {
        points(connection, at, false, cx);
    }
    let receipt = collect_action_receipt(
        connection,
        &ctx.target,
        &ctx.before_tabs,
        if submit {
            popup_watch_counted(&ctx.bridge, ctx.before_popups)
        } else {
            PopupWatch::Never
        },
        cx,
    )
    .await;
    let name = ctx.called;
    let tab = ctx.tab;
    let then = if submit { ", and pressed Enter" } else { "" };
    let went = went.map_or(String::new(), |to| format!(" The page went to {to}."));
    let warning = readback
        .as_ref()
        .and_then(|field| replies::type_readback_warning(&name, &text_typed, clear, field));
    let msg = match warning {
        Some(warning) => format!("{warning}{went}"),
        None => format!("Typed into {name}{then}.{went}"),
    };
    with_optional_snapshot(connection, tab, params, msg, receipt, cancel, cx).await
}

fn parse_press_params(params: &Value) -> Result<(String, Vec<String>, String), Error> {
    let raw_key = params
        .get("key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`key` is the key to press, such as Enter.",
            )
        })?;
    let raw_modifiers: Vec<String> = params
        .get("modifiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let action = match params.get("action") {
        None | Some(Value::Null) => "press".to_string(),
        Some(Value::String(s)) if matches!(s.as_str(), "press" | "down" | "up") => s.clone(),
        Some(other) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                format!("{other} is not valid for `action`. Use \"press\", \"down\", or \"up\"."),
            ));
        }
    };
    let (key, modifiers) = parse_key_combo(raw_key, &raw_modifiers);
    Ok((key, modifiers, action))
}

async fn press(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (key, modifiers, action) = parse_press_params(params)?;
    let pressed = describe_key_combo(&key, &modifiers);
    let action_label = action.clone();
    let (ctx, went) = run_tab_action(connection, params, cancel.as_ref(), cx, move |page| {
        let before = match page.cached_loader_id() {
            Some(id) => id,
            None => page.document().map_err(failed)?,
        };
        let before_nav_seq = page.nav_seq();
        page.press_action(&key, &modifiers, &action)
            .map_err(trouble)?;
        Ok(page.settle_after_action(&before, before_nav_seq, FOLLOW))
    })
    .await?;
    let receipt = collect_action_receipt(
        connection,
        &ctx.target,
        &ctx.before_tabs,
        popup_watch_counted(&ctx.bridge, ctx.before_popups),
        cx,
    )
    .await;
    let went = went.map_or(String::new(), |to| format!(" The page went to {to}."));
    let verb = match action_label.as_str() {
        "down" => "Held down",
        "up" => "Released",
        _ => "Pressed",
    };
    let msg = format!("{verb} {pressed}.{went}");
    with_optional_snapshot(connection, ctx.tab, params, msg, receipt, cancel, cx).await
}

fn scroll_delta(direction: &str, amount: f64) -> (f64, f64) {
    match direction {
        "up" => (0., -amount),
        "left" => (-amount, 0.),
        "right" => (amount, 0.),
        _ => (0., amount),
    }
}

async fn scroll(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let amount = params.get("amount").and_then(Value::as_f64).unwrap_or(600.);
    if params.get("ref").is_some() {
        if let Some(direction) = opt_str(params, "direction") {
            let (dx, dy) = scroll_delta(direction, amount);
            let (ctx, (at, report)) = run_element_action(
                connection,
                params,
                cancel.as_ref(),
                false,
                true,
                cx,
                move |page, el| {
                    let at = match el.ref_target.clone() {
                        RefTarget::Renderer {
                            frame_id,
                            node_id,
                            frame_offset,
                        } => {
                            let (x, y) =
                                page.renderer_node_center(&el.bridge, &frame_id, node_id)?;
                            (x + frame_offset.0, y + frame_offset.1)
                        }
                        RefTarget::Cdp {
                            node,
                            child_session,
                        } => page.middle_of_in(child_session.as_deref(), node)?,
                    };
                    let report = page.scroll_at(at, dx, dy)?;
                    Ok((at, report))
                },
            )
            .await?;
            points(connection, at, false, cx);
            let msg = super::scroll_settle::describe(
                Some(ctx.called.as_str()),
                direction,
                amount,
                report,
            );
            return with_optional_snapshot(connection, ctx.tab, params, msg, None, cancel, cx)
                .await;
        }
        let (ctx, _) = run_element_action(
            connection,
            params,
            cancel.as_ref(),
            false,
            true,
            cx,
            move |page, el| match el.ref_target.clone() {
                RefTarget::Renderer {
                    frame_id, node_id, ..
                } => page.scroll_renderer_node(&el.bridge, &frame_id, node_id),
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page.scroll_to_in(child_session.as_deref(), node),
            },
        )
        .await?;
        let msg = format!("Scrolled to {}.", ctx.called);
        return with_optional_snapshot(connection, ctx.tab, params, msg, None, cancel, cx).await;
    }
    let direction = opt_str(params, "direction").unwrap_or("down");
    let (dx, dy) = scroll_delta(direction, amount);
    let (ctx, report) = run_tab_action(connection, params, cancel.as_ref(), cx, move |page| {
        page.scroll_by(dx, dy).map_err(trouble)
    })
    .await?;
    let msg = super::scroll_settle::describe(None, direction, amount, report);
    with_optional_snapshot(connection, ctx.tab, params, msg, None, cancel, cx).await
}

async fn select(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let wanted: Vec<String> = params
        .get("values")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if wanted.is_empty() {
        return Err(bad_request(
            "`values` lists the options to choose, by value or label.",
        ));
    }
    let (ctx, chosen) = run_element_action(
        connection,
        params,
        cancel.as_ref(),
        true,
        true,
        cx,
        move |page, el| match el.ref_target.clone() {
            RefTarget::Renderer {
                frame_id, node_id, ..
            } => page.select_renderer_node(&el.bridge, &frame_id, node_id, &wanted),
            RefTarget::Cdp {
                node,
                child_session,
            } => page.select_in(child_session.as_deref(), node, &wanted),
        },
    )
    .await?;
    let receipt = collect_action_receipt(
        connection,
        &ctx.target,
        &ctx.before_tabs,
        PopupWatch::Never,
        cx,
    )
    .await;
    let msg = format!("Chose {} in {}.", chosen.join(", "), ctx.called);
    with_optional_snapshot(connection, ctx.tab, params, msg, receipt, cancel, cx).await
}

async fn hover(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (ctx, at) = run_element_action(
        connection,
        params,
        cancel.as_ref(),
        true,
        true,
        cx,
        move |page, el| match el.ref_target.clone() {
            RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            } => page.hover_renderer_node(&el.bridge, &frame_id, node_id, frame_offset),
            RefTarget::Cdp {
                node,
                child_session,
            } => page.hover_node_in(child_session.as_deref(), node),
        },
    )
    .await?;
    points(connection, at, false, cx);
    Ok(json!({ "text": format!("The pointer is over {}.", ctx.called) }))
}

#[derive(Debug)]
struct WaitParams {
    what: Wait,
    value: String,
    arg: Value,
    conditions: Option<Vec<WatchCondition>>,
    timeout: Duration,
}

fn parse_watch_conditions(params: &Value) -> Result<Vec<WatchCondition>, Error> {
    let arr = params
        .get("conditions")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`conditions` must be a non-empty array when `for` is \"watch\".",
            )
        })?;
    let mut conditions = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let kind = item
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| matches!(*s, "selector" | "text" | "url" | "attribute" | "network"))
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    format!(
                        "Condition {} `kind` must be selector, text, url, attribute, or network.",
                        idx + 1
                    ),
                )
            })?
            .to_string();
        let value = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    format!("Condition {} is missing a non-empty `value`.", idx + 1),
                )
            })?
            .to_string();
        let state = match item.get("state") {
            None | Some(Value::Null) => None,
            Some(Value::String(s))
                if matches!(s.as_str(), "attached" | "visible" | "hidden" | "detached") =>
            {
                Some(s.clone())
            }
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!(
                        "Condition {} `state` must be attached, visible, hidden, or detached.",
                        idx + 1
                    ),
                ));
            }
        };
        let attribute = match item.get("attribute") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!(
                        "Condition {} `attribute` must be a non-empty string.",
                        idx + 1
                    ),
                ));
            }
        };
        if kind == "attribute" && attribute.is_none() {
            return Err(Error::new(
                code::BAD_REQUEST,
                format!(
                    "Condition {} with kind \"attribute\" requires `attribute`.",
                    idx + 1
                ),
            ));
        }
        let expected = match item.get("expected") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!("Condition {} `expected` must be a string.", idx + 1),
                ));
            }
        };
        conditions.push(WatchCondition {
            kind,
            value,
            state,
            attribute,
            expected,
        });
    }
    Ok(conditions)
}

fn parse_wait_params(params: &Value) -> Result<WaitParams, Error> {
    let state = match params.get("state") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(match s.as_str() {
            "attached" => SelectorState::Attached,
            "visible" => SelectorState::Visible,
            "hidden" => SelectorState::Hidden,
            "detached" => SelectorState::Detached,
            _ => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    "`state` must be attached, visible, hidden, or detached.",
                ));
            }
        }),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`state` must be attached, visible, hidden, or detached.",
            ));
        }
    };
    let timeout = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(10_000);
    let timeout = Duration::from_millis(timeout.min(60_000));
    if params.get("for").and_then(Value::as_str) == Some("watch") {
        let conditions = parse_watch_conditions(params)?;
        return Ok(WaitParams {
            what: Wait::Load,
            value: String::new(),
            arg: Value::Null,
            conditions: Some(conditions),
            timeout,
        });
    }
    let what = match params.get("for").and_then(Value::as_str) {
        Some("load") => Wait::Load,
        Some("text") => Wait::Text,
        Some("url") => Wait::Url,
        Some("selector") => match state {
            Some(st) => Wait::SelectorState(st),
            None => Wait::Selector,
        },
        Some("networkidle") => Wait::NetworkIdle,
        Some("function") => Wait::Function,
        _ => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`for` is load, text, url, selector, networkidle, function, or watch.",
            ));
        }
    };
    let value = params
        .get("value")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if value.is_empty() && !matches!(what, Wait::Load | Wait::NetworkIdle) {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`value` is the text, url fragment, CSS selector or JS predicate function to wait for.",
        ));
    }
    let arg = params.get("arg").cloned().unwrap_or(Value::Null);
    Ok(WaitParams {
        what,
        value,
        arg,
        conditions: None,
        timeout,
    })
}

async fn wait(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let _ = parse_wait_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let params = params.clone();
    off_main(cx, move || {
        run_wait_blocking(&ph.target, ph.ffi, &ph.bridge, &live, &params)
    })
    .await
}

pub(super) fn run_wait_blocking(
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: &RendererBridge,
    live: &Live,
    params: &Value,
) -> Result<Value, Error> {
    let WaitParams {
        what,
        value,
        arg,
        conditions,
        timeout,
    } = parse_wait_params(params)?;
    let cancel_flag = live.cancel_flag();
    let page = attach_to_act(target, ffi, live)?;
    if let Some(conditions) = conditions {
        let hit = page
            .wait_watch(&conditions, timeout, cancel_flag.as_ref(), Some(bridge))
            .map_err(wait_error)?;
        return match hit {
            Some(h) => Ok(json!({
                "text": format!("Matched condition {} ({}: {}).", h.matched_index, h.kind, h.value),
                "happened": true,
                "matched_index": h.matched_index,
                "kind": h.kind,
                "value": h.value,
                "detail": h.detail,
            })),
            None => Ok(json!({
                "text": "It did not happen in time.",
                "happened": false,
            })),
        };
    }
    if what == Wait::Function {
        let (came, result_val) = page
            .wait_for_function(&value, &arg, timeout, cancel_flag.as_ref())
            .map_err(wait_error)?;
        let text = if came {
            format!("It happened. Value: {result_val}")
        } else {
            "It did not happen in time.".to_string()
        };
        return Ok(json!({ "text": text, "happened": came, "value": result_val }));
    }
    let came = page
        .wait_cancellable_with_bridge(what, &value, timeout, cancel_flag.as_ref(), Some(bridge))
        .map_err(wait_error)?;
    let text = match came {
        true => "It happened.",
        false => "It did not happen in time.",
    };
    Ok(json!({ "text": text, "happened": came }))
}

/// Validates output file path for agent file-writing tools
/// (`screenshot.path`, `fetch.save_as`, `wait_for_download.save_as`,
/// `pdf.path`, `network(action="har").save_as`).
pub(crate) fn validate_write_path(raw: &str) -> Result<PathBuf, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "Output file path must be non-empty.",
        ));
    }
    Ok(PathBuf::from(trimmed))
}

/// Frames CEF delivers after a capture asks for one before the picture is
/// taken. The first can still be the compositor's previous draw: a change
/// committed by the page lands in the frame after the begin-frame that
/// picks it up.
const FRESH_FRAMES: u64 = 2;
/// How long a capture waits for those frames before it settles for the
/// newest one held.
const FRESH_FRAME_WAIT: Duration = Duration::from_millis(300);
/// How often a capture still waiting with no new frame asks CEF to draw
/// again, in case a begin-frame was paced away.
const FRESH_FRAME_REPULSE: Duration = Duration::from_millis(20);

/// The off-screen frame drawn after this call, not the one already held,
/// which may predate the agent's last change to the page. Falls back to the
/// held frame if CEF draws nothing in time.
async fn fresh_osr_frame(
    webview: &Entity<gpui_cef::Webview>,
    cx: &mut AsyncApp,
) -> Option<gpui_cef::OsrFrameHandle> {
    let asked = cx.update(|cx| {
        let view = webview.read(cx);
        let seq = view.osr_frames_painted();
        view.request_fresh_osr_frame();
        seq
    });
    let started = std::time::Instant::now();
    let mut last_pulse = started;
    let mut seen = asked;
    loop {
        cx.background_executor()
            .timer(Duration::from_millis(2))
            .await;
        let painted = cx.update(|cx| webview.read(cx).osr_frames_painted());
        if painted >= asked + FRESH_FRAMES || started.elapsed() >= FRESH_FRAME_WAIT {
            break;
        }
        // A frame came in but not the last one needed: ask for the next now
        // rather than at the idle pace.
        if painted > seen || last_pulse.elapsed() >= FRESH_FRAME_REPULSE {
            seen = painted;
            cx.update(|cx| webview.read(cx).request_fresh_osr_frame());
            last_pulse = std::time::Instant::now();
        }
    }
    cx.update(|cx| webview.read(cx).capture_osr_frame())
}

async fn screenshot(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let full_page = params
        .get("full_page")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let format = match params.get("format").and_then(Value::as_str) {
        None | Some("jpeg") => "jpeg".to_string(),
        Some("png") => "png".to_string(),
        Some(_) => return Err(Error::new(code::BAD_REQUEST, "`format` is jpeg or png.")),
    };
    let quality = params
        .get("quality")
        .and_then(Value::as_u64)
        .unwrap_or(80)
        .clamp(1, 100) as u8;
    let scale_css = match params.get("scale").and_then(Value::as_str) {
        None | Some("css") => true,
        Some("device") => false,
        Some(_) => return Err(Error::new(code::BAD_REQUEST, "`scale` is css or device.")),
    };
    let path = match params.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(validate_write_path(s)?.to_string_lossy().into_owned()),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`path` must be a file path string.",
            ));
        }
    };
    let opts = ScreenshotOptions {
        format,
        quality,
        scale_css,
        full_page,
        path,
    };
    let (tab, target, ffi, webview, doc_check, ref_target) = match params.get("ref") {
        Some(_) => {
            let el = element(connection, params, cancel.as_ref(), cx).await?;
            (
                el.tab,
                el.target,
                el.ffi,
                el.webview,
                el.document.map(|doc| (doc, el.ref_name)),
                Some(el.ref_target),
            )
        }
        None => {
            let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
            (ph.tab, ph.target, ph.ffi, ph.webview, None, None)
        }
    };

    // Fast path: zero-copy OSR IOSurface capture (zero CDP round-trip).
    if ref_target.is_none() && !full_page {
        let handle = if cx.update(|cx| webview.read(cx).is_windowed()) {
            None
        } else {
            fresh_osr_frame(&webview, cx).await
        };
        if let Some(handle) = handle {
            let format_jpeg = opts.format != "png";
            let quality = opts.quality;
            let scale_css = opts.scale_css;
            let save_path = opts.path.clone();
            let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
            let (data, saved_path, mime, byte_len) = off_main(cx, move || {
                live.check()?;
                let captured = handle
                    .encode_cached(scale_css, format_jpeg, quality)
                    .map_err(failed)?;
                let byte_len = captured.bytes.len();
                if let Some(ref dest) = save_path {
                    std::fs::write(dest, &captured.bytes).map_err(|e| {
                        failed(format!("Could not write screenshot to {dest}: {e}"))
                    })?;
                    Ok((None, Some(dest.clone()), captured.mime, byte_len))
                } else {
                    let data = base64::engine::general_purpose::STANDARD.encode(&captured.bytes);
                    Ok((Some(data), None, captured.mime, byte_len))
                }
            })
            .await?;
            if let Some(data) = data {
                return Ok(json!({
                    "text": format!("A picture of {}.", tab_name(tab)),
                    "image": { "data": data, "mime": mime },
                    "bytes": byte_len,
                }));
            } else if let Some(path) = saved_path {
                return Ok(json!({
                    "text": format!("Saved screenshot to {path} ({byte_len} bytes)."),
                    "path": path,
                    "mime": mime,
                    "bytes": byte_len,
                }));
            }
        }
    }

    // The picture of the view above needs no page; anything past it does.
    refuse_while_dialog_open(&target)?;
    let renderer_bridge = matches!(ref_target, Some(RefTarget::Renderer { .. }))
        .then(|| cx.update(|cx| webview.read(cx).renderer_bridge()));
    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&target, ffi, &live)?;
        if let Some((ref doc, ref rname)) = doc_check {
            check_document(&page, doc, rname)?;
        }
        match ref_target {
            Some(RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            }) => {
                let bridge = renderer_bridge.ok_or_else(|| {
                    failed("Renderer bridge is unavailable for element screenshot.")
                })?;
                page.screenshot_renderer_node(&bridge, &frame_id, node_id, frame_offset, &opts)
                    .map_err(trouble)
            }
            Some(RefTarget::Cdp {
                node,
                child_session,
            }) => page
                .screenshot_with_session(child_session.as_deref(), Some(node), &opts)
                .map_err(trouble),
            None => page
                .screenshot_with_session(None, None, &opts)
                .map_err(trouble),
        }
    })
    .await;
    let out = forget_if_stale(connection, tab, outcome, cx)?;
    if let Some(data) = out.data {
        Ok(json!({
            "text": format!("A picture of {}.", tab_name(tab)),
            "image": { "data": data, "mime": out.mime },
            "bytes": out.bytes,
        }))
    } else if let Some(path) = out.path {
        Ok(json!({
            "text": format!("Saved screenshot to {path} ({} bytes).", out.bytes),
            "path": path,
            "mime": out.mime,
            "bytes": out.bytes,
        }))
    } else {
        Err(failed("Chromium gave no picture"))
    }
}

fn parse_eval_params(params: &Value) -> Result<(String, Duration), Error> {
    let expression = params
        .get("expression")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`expression` is the JavaScript expression to evaluate.",
            )
        })?
        .to_string();
    let timeout_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(10_000)
        .clamp(100, 60_000);
    Ok((expression, Duration::from_millis(timeout_ms)))
}

async fn eval_js(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let _ = parse_eval_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let params = params.clone();
    off_main(cx, move || {
        run_eval_blocking(&ph.target, ph.ffi, &ph.bridge, &live, &params)
    })
    .await
}

fn eval_trouble(err: Trouble, cancel: &AtomicBool) -> Error {
    if cancel.load(Ordering::SeqCst) {
        return cancelled_error();
    }
    if let Trouble::Failed(ref msg) = err {
        if msg.eq_ignore_ascii_case("cancelled.") || msg.eq_ignore_ascii_case("cancelled") {
            return cancelled_error();
        }
    }
    trouble(err)
}

pub(super) fn run_eval_blocking(
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: &RendererBridge,
    live: &Live,
    params: &Value,
) -> Result<Value, Error> {
    let (expression, timeout) = parse_eval_params(params)?;
    let page = attach_to_act(target, ffi, live)?;
    let outcome = match live.cancel_flag() {
        Some(flag) => page
            .eval_cancellable(&expression, timeout, &flag)
            .map_err(|err| eval_trouble(err, &flag)),
        None => {
            let never = AtomicBool::new(false);
            page.eval_cancellable(&expression, timeout, &never)
                .map_err(|err| eval_trouble(err, &never))
        }
    };
    bridge.bump_dirty();
    let val = outcome?;
    let text = match &val {
        Value::Null => "null".to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    Ok(json!({ "text": text, "value": val }))
}

#[derive(Debug)]
enum FetchParams {
    Single {
        url: String,
        method: String,
        headers: Value,
        body: Option<String>,
        save_as: Option<String>,
    },
    Batch {
        requests: Vec<FetchRequest>,
        concurrency: usize,
    },
}

fn parse_fetch_params(params: &Value) -> Result<FetchParams, Error> {
    if let Some(raw_requests) = params.get("requests").filter(|v| !v.is_null()) {
        let arr = raw_requests
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    "`requests` must be a non-empty array of request objects.",
                )
            })?;
        let mut requests = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let url = item
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        format!("Request {} is missing a non-empty `url`.", idx + 1),
                    )
                })?
                .to_string();
            let method = match item.get("method") {
                None | Some(Value::Null) => "GET".to_string(),
                Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        format!("Request {} `method` must be a non-empty string.", idx + 1),
                    ));
                }
            };
            let headers = match item.get("headers") {
                None | Some(Value::Null) => json!({}),
                Some(v) if v.is_object() => v.clone(),
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        format!("Request {} `headers` must be an object.", idx + 1),
                    ));
                }
            };
            let body = match item.get("body") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        format!("Request {} `body` must be a string.", idx + 1),
                    ));
                }
            };
            requests.push(FetchRequest {
                url,
                method,
                headers,
                body,
            });
        }
        let concurrency = params
            .get("concurrency")
            .and_then(Value::as_u64)
            .unwrap_or(6)
            .clamp(1, 16) as usize;
        return Ok(FetchParams::Batch {
            requests,
            concurrency,
        });
    }

    let url = params
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`url` is the URL to fetch."))?
        .to_string();
    let method = params
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_string();
    let headers = params.get("headers").cloned().unwrap_or_else(|| json!({}));
    let body = params
        .get("body")
        .and_then(Value::as_str)
        .map(str::to_string);
    let save_as = match params.get("save_as") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(validate_write_path(s)?.to_string_lossy().into_owned()),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`save_as` must be a file path string.",
            ));
        }
    };
    Ok(FetchParams::Single {
        url,
        method,
        headers,
        body,
        save_as,
    })
}

async fn fetch_url(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    match parse_fetch_params(params)? {
        FetchParams::Single {
            url,
            method,
            headers,
            body,
            save_as,
        } => {
            let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
            let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
            let mut result = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .fetch(&url, &method, &headers, body.as_deref(), save_as.as_deref())
                    .map_err(trouble)
            })
            .await?;

            let status = result["status"].as_u64().unwrap_or(0);
            let res_url = result["url"].as_str().unwrap_or_default();
            let text = if let Some(path) = result["path"].as_str() {
                let bytes = result["bytes"].as_u64().unwrap_or(0);
                format!("HTTP {status} {res_url} — saved {bytes} bytes to {path}.")
            } else {
                let body_str = result["body"].as_str().unwrap_or_default();
                let preview: String = body_str.chars().take(60_000).collect();
                format!("HTTP {status} {res_url}\n\n{preview}")
            };
            if let Some(obj) = result.as_object_mut() {
                obj.insert("text".to_string(), Value::String(text));
            }
            Ok(result)
        }
        FetchParams::Batch {
            requests,
            concurrency,
        } => {
            let guardrails = cx.update(|cx| guardrails_of(connection, cx));
            if !guardrails.is_unrestricted() {
                for req in &requests {
                    if let Some(addr) = absolute_fetch_address(&req.url) {
                        guardrails.check_address(&addr, "`fetch`")?;
                    }
                }
            }
            let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
            let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
            let results = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .fetch_all(&requests, concurrency)
                    .map_err(trouble)
            })
            .await?;
            let count = results.len();
            let ok_count = results
                .iter()
                .filter(|r| r["ok"].as_bool().unwrap_or(false))
                .count();
            let text = format!("Fetched {count} requests ({ok_count} ok).");
            Ok(json!({
                "text": text,
                "results": results,
                "count": count,
            }))
        }
    }
}

fn parse_log_params(params: &Value) -> (bool, usize) {
    let clear = params
        .get("clear")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    (clear, limit)
}

async fn console_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (clear, limit) = parse_log_params(params);
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let _live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let raw = cx.update(|cx| ph.webview.read(cx).console_logs(clear, limit));
    let entries: Vec<Value> = raw
        .into_iter()
        .map(|e| {
            json!({
                "type": e.level,
                "text": e.text,
                "source": e.source,
                "line": e.line,
                "timestamp": e.timestamp,
            })
        })
        .collect();
    let text = if entries.is_empty() {
        "No console messages.".to_string()
    } else {
        entries
            .iter()
            .map(|e| {
                let kind = e["type"].as_str().unwrap_or("log");
                let msg = e["text"].as_str().unwrap_or_default();
                format!("[{kind}] {msg}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut val = json!({ "text": text, "entries": entries });
    let nonce = cx.update(|cx| super::connection_nonce(connection, cx));
    let mode = crate::settings::current().agent_security_mode;
    if mode != crate::settings::AgentSecurityMode::Unrestricted {
        sanitize_json_strings(&mut val, mode, &nonce);
    }
    Ok(val)
}

#[derive(Debug, PartialEq)]
enum NetworkAction {
    List {
        clear: bool,
        limit: usize,
    },
    Body {
        request_id: String,
    },
    Apis {
        filter: Option<String>,
        limit: usize,
    },
    Har {
        save_as: Option<PathBuf>,
    },
    Block {
        urls: Vec<String>,
    },
    Mock {
        rules: Vec<MockRule>,
    },
    ClearRules,
}

fn parse_network_params(params: &Value) -> Result<NetworkAction, Error> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list");
    match action {
        "list" => {
            let (clear, limit) = parse_log_params(params);
            Ok(NetworkAction::List { clear, limit })
        }
        "body" => {
            let request_id = params
                .get("request_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`request_id` is required when `action` is \"body\".",
                    )
                })?
                .to_string();
            Ok(NetworkAction::Body { request_id })
        }
        "apis" => {
            let filter = params
                .get("filter")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 200) as usize;
            Ok(NetworkAction::Apis { filter, limit })
        }
        "har" => {
            let save_as = match params.get("save_as") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.trim().is_empty() => None,
                Some(Value::String(s)) => Some(validate_write_path(s)?),
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        "`save_as` must be a file path string.",
                    ));
                }
            };
            Ok(NetworkAction::Har { save_as })
        }
        "block" => {
            let arr = params
                .get("urls")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`urls` array is required when `action` is \"block\".",
                    )
                })?;
            let mut urls = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Error::new(
                            code::BAD_REQUEST,
                            "`urls` entries must be non-empty URL pattern strings.",
                        )
                    })?;
                urls.push(s.to_string());
            }
            Ok(NetworkAction::Block { urls })
        }
        "mock" => {
            let arr = params
                .get("rules")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`rules` array is required when `action` is \"mock\".",
                    )
                })?;
            let mut rules = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let url_pattern = item
                    .get("url_pattern")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Error::new(
                            code::BAD_REQUEST,
                            format!("Rule {} is missing a non-empty `url_pattern`.", idx + 1),
                        )
                    })?
                    .to_string();
                let status_u64 = item
                    .get("status")
                    .and_then(Value::as_u64)
                    .filter(|&s| (100..=599).contains(&s))
                    .ok_or_else(|| {
                        Error::new(
                            code::BAD_REQUEST,
                            format!(
                                "Rule {} `status` must be an HTTP status (100-599).",
                                idx + 1
                            ),
                        )
                    })?;
                let mut headers = Vec::new();
                if let Some(hdrs) = item.get("headers") {
                    if !hdrs.is_null() {
                        let map = hdrs.as_object().ok_or_else(|| {
                            Error::new(
                                code::BAD_REQUEST,
                                format!("Rule {} `headers` must be an object.", idx + 1),
                            )
                        })?;
                        for (k, v) in map {
                            let val = v
                                .as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| v.to_string());
                            headers.push((k.clone(), val));
                        }
                    }
                }
                let body = item
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                rules.push(MockRule {
                    url_pattern,
                    status: status_u64 as u16,
                    headers,
                    body,
                });
            }
            Ok(NetworkAction::Mock { rules })
        }
        "clear_rules" => Ok(NetworkAction::ClearRules),
        other => Err(Error::new(
            code::BAD_REQUEST,
            format!(
                "{other:?} is not valid for `action`. Use \"list\", \"body\", \"apis\", \"har\", \
                 \"block\", \"mock\", or \"clear_rules\"."
            ),
        )),
    }
}

fn format_api_endpoints_reply(apis: Vec<Value>) -> Value {
    let text = if apis.is_empty() {
        "No API endpoints observed.".to_string()
    } else {
        apis.iter()
            .map(|a| {
                let method = a["method"].as_str().unwrap_or("GET");
                let origin = a["origin"].as_str().unwrap_or_default();
                let template = a["template"].as_str().unwrap_or_default();
                let url = if !origin.is_empty() || !template.is_empty() {
                    format!("{origin}{template}")
                } else {
                    a["sample_url"].as_str().unwrap_or_default().to_string()
                };
                let count = a["count"].as_u64().unwrap_or(1);
                let mut extras = Vec::new();
                if let Some(op) = a["graphql_op"].as_str().filter(|s| !s.is_empty()) {
                    extras.push(format!("op={op}"));
                }
                if let Some(params) = a["pagination_params"].as_array().filter(|p| !p.is_empty()) {
                    let list: Vec<&str> = params.iter().filter_map(Value::as_str).collect();
                    if !list.is_empty() {
                        extras.push(format!("pagination=[{}]", list.join(",")));
                    }
                }
                if let Some(hdrs) = a["auth_headers"].as_array().filter(|h| !h.is_empty()) {
                    let list: Vec<&str> = hdrs.iter().filter_map(Value::as_str).collect();
                    if !list.is_empty() {
                        extras.push(format!("auth=[{}]", list.join(",")));
                    }
                }
                if extras.is_empty() {
                    format!("{method} {url} ({count}x)")
                } else {
                    format!("{method} {url} ({count}x; {})", extras.join(", "))
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    json!({ "text": text, "apis": apis })
}

pub(super) fn run_network_list_or_body_blocking(
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    live: &Live,
    params: &Value,
) -> Result<Value, Error> {
    match parse_network_params(params)? {
        NetworkAction::List { clear, limit } => {
            let entries = attach_to_act(target, ffi, live)?.network_logs(clear, limit);
            let text = if entries.is_empty() {
                "No network requests.".to_string()
            } else {
                entries
                    .iter()
                    .map(|e| {
                        let method = e["method"].as_str().unwrap_or("GET");
                        let url = e["url"].as_str().unwrap_or_default();
                        let id_prefix = e["request_id"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(|id| format!("id={id} "))
                            .unwrap_or_default();
                        if let Some(status) = e["status"].as_u64() {
                            format!("{id_prefix}{method} {status} {url}")
                        } else if let Some(err) = e["error"].as_str() {
                            format!("{id_prefix}{method} ERR({err}) {url}")
                        } else {
                            format!("{id_prefix}{method} - {url}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(json!({ "text": text, "entries": entries, "requests": entries }))
        }
        NetworkAction::Body { request_id } => {
            let res = attach_to_act(target, ffi, live)?
                .network_response_body(&request_id)
                .map_err(trouble)?;
            let body_str = res["body"].as_str().unwrap_or_default();
            let preview: String = body_str.chars().take(60_000).collect();
            Ok(json!({
                "text": preview,
                "request_id": res["request_id"],
                "body": res["body"],
                "base64_encoded": res["base64_encoded"],
            }))
        }
        NetworkAction::Apis { filter, limit } => {
            let apis = attach_to_act(target, ffi, live)?.api_endpoints(filter.as_deref(), limit);
            Ok(format_api_endpoints_reply(apis))
        }
        _ => Err(failed("Unsupported fast-path network action.".to_string())),
    }
}

async fn network_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let action = parse_network_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    match action {
        NetworkAction::List { .. } | NetworkAction::Body { .. } | NetworkAction::Apis { .. } => {
            let params = params.clone();
            let mut val = off_main(cx, move || {
                run_network_list_or_body_blocking(&ph.target, ph.ffi, &live, &params)
            })
            .await?;
            let nonce = cx.update(|cx| super::connection_nonce(connection, cx));
            let mode = crate::settings::current().agent_security_mode;
            if mode != crate::settings::AgentSecurityMode::Unrestricted {
                sanitize_json_strings(&mut val, mode, &nonce);
            }
            Ok(val)
        }
        NetworkAction::Har { save_as } => {
            let har = off_main(cx, move || {
                Ok(attach_to_act(&ph.target, ph.ffi, &live)?.export_har())
            })
            .await?;
            if let Some(dest) = save_as {
                let bytes = off_main(cx, move || write_har_file(dest, &har)).await?;
                Ok(json!({
                    "text": format!("Saved HAR to {} ({} bytes).", bytes.0.display(), bytes.1),
                    "path": bytes.0.to_string_lossy(),
                    "bytes": bytes.1,
                }))
            } else {
                let text = serde_json::to_string(&har).unwrap_or_else(|_| har.to_string());
                let mut val = json!({ "text": text, "har": har });
                let nonce = cx.update(|cx| super::connection_nonce(connection, cx));
                let mode = crate::settings::current().agent_security_mode;
                if mode != crate::settings::AgentSecurityMode::Unrestricted {
                    sanitize_json_strings(&mut val, mode, &nonce);
                }
                Ok(val)
            }
        }
        NetworkAction::Block { urls } => {
            let urls_bg = urls.clone();
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .set_blocked_urls(&urls_bg)
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({
                "text": format!("Blocking {} URL pattern(s).", urls.len()),
                "urls": urls,
            }))
        }
        NetworkAction::Mock { rules } => {
            let count = rules.len();
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .set_mock_rules(rules)
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({
                "text": format!("Installed {} mock rule(s).", count),
                "count": count,
            }))
        }
        NetworkAction::ClearRules => {
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .clear_network_rules()
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({ "text": "Cleared all network block and mock rules." }))
        }
    }
}

fn parse_dialog_params(params: &Value) -> (bool, Option<String>) {
    let accept = params
        .get("accept")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let prompt_text = params
        .get("prompt_text")
        .and_then(Value::as_str)
        .map(str::to_string);
    (accept, prompt_text)
}

async fn dialog_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (accept, prompt_text) = parse_dialog_params(params);
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let bridge = ph.bridge;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let info = off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .handle_dialog(accept, prompt_text.as_deref())
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    let text = if accept {
        "Accepted the dialog."
    } else {
        "Dismissed the dialog."
    };
    Ok(json!({ "text": text, "dialog": info }))
}

fn parse_paste_params(params: &Value) -> Result<(String, Option<String>), Error> {
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`text` is what to paste."))?
        .to_string();
    let html = params
        .get("html")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok((text, html))
}

async fn paste(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (text, html) = parse_paste_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let tab_mutex = tab_lock(ph.tab);
    let _tab_guard = tab_mutex.lock().await;
    let bridge = ph.bridge;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .paste(&text, html.as_deref())
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    Ok(json!({ "text": "Pasted." }))
}

fn parse_upload_files(params: &Value) -> Result<Vec<String>, Error> {
    let arr = params
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`files` must be an array of local file paths (or [] to clear).",
            )
        })?;
    let mut resolved = Vec::with_capacity(arr.len());
    for entry in arr {
        let raw = entry
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    "`files` entries must be non-empty file path strings.",
                )
            })?;
        let canon = std::fs::canonicalize(raw).map_err(|e| {
            Error::new(
                code::BAD_REQUEST,
                format!("File {raw:?} does not exist or cannot be accessed: {e}"),
            )
        })?;
        if !canon.is_file() {
            return Err(Error::new(
                code::BAD_REQUEST,
                format!("Path {raw:?} is not a regular file."),
            ));
        }
        resolved.push(canon.to_string_lossy().into_owned());
    }
    Ok(resolved)
}

async fn upload(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let files = parse_upload_files(params)?;
    let count = files.len();
    if params.get("ref").is_some() {
        let el = element(connection, params, cancel.as_ref(), cx).await?;
        let tab = el.tab;
        let tab_mutex = tab_lock(tab);
        let _tab_guard = tab_mutex.lock().await;
        let name = el.called;
        let bridge = Arc::clone(&el.bridge);
        let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
        let outcome = off_main(cx, move || {
            let page = attach_to_act(&el.target, el.ffi, &live)?;
            if let Some(ref doc) = el.document {
                check_document(&page, doc, &el.ref_name)?;
            }
            match el.ref_target {
                RefTarget::Renderer {
                    frame_id, node_id, ..
                } => page
                    .upload_files_to_renderer_node(&el.bridge, &frame_id, node_id, &files)
                    .map_err(trouble),
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page
                    .upload_files_to_node(child_session.as_deref(), node, &files)
                    .map_err(trouble),
            }
        })
        .await;
        forget_if_stale(connection, tab, outcome, cx)?;
        bridge.bump_dirty();
        let msg = if count == 0 {
            format!("Cleared files on {name}.")
        } else {
            format!(
                "Uploaded {count} file{} to {name}.",
                if count == 1 { "" } else { "s" }
            )
        };
        with_optional_snapshot(connection, tab, params, msg, None, cancel, cx).await
    } else {
        let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
        let tab = ph.tab;
        let tab_mutex = tab_lock(tab);
        let _tab_guard = tab_mutex.lock().await;
        let bridge = ph.bridge;
        let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
        off_main(cx, move || {
            attach_to_act(&ph.target, ph.ffi, &live)?
                .upload_files_to_last_chooser(&files)
                .map_err(trouble)
        })
        .await?;
        bridge.bump_dirty();
        let msg = if count == 0 {
            "Cleared files on the intercepted file chooser.".to_string()
        } else {
            format!(
                "Uploaded {count} file{} to the intercepted file chooser.",
                if count == 1 { "" } else { "s" }
            )
        };
        with_optional_snapshot(connection, tab, params, msg, None, cancel, cx).await
    }
}

fn downloads_tool(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    super::native_tools::downloads(connection, params, cancel, cx)
}

fn parse_wait_for_download_params(
    params: &Value,
) -> Result<(Duration, Option<u64>, Option<PathBuf>), Error> {
    let timeout_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(30_000)
        .clamp(100, 110_000);
    let since_key = match params.get("since_key") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`since_key` must be a non-negative integer.",
            )
        })?),
    };
    let save_as = match params.get("save_as") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(validate_write_path(s)?),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`save_as` must be a file or directory path string.",
            ));
        }
    };
    Ok((Duration::from_millis(timeout_ms), since_key, save_as))
}

fn default_download_dir_override() -> PathBuf {
    let dir = crate::dev::var_os("ORBIT_DOWNLOAD_DIR")
        .map(PathBuf::from)
        .or_else(|| crate::settings::current().downloads_dir.clone())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Downloads")))
        .unwrap_or_else(std::env::temp_dir);
    let mut path = dir.into_os_string();
    let sep = std::path::MAIN_SEPARATOR.to_string();
    if !path.to_string_lossy().ends_with(&sep) {
        path.push(&sep);
    }
    PathBuf::from(path)
}

/// RAII guard that clears an armed `save_as` download override if
/// `wait_for_download` times out, errors, is cancelled, or is dropped before a
/// new download consumes it.
struct SaveAsResetGuard {
    webview: Option<gpui::WeakEntity<Webview>>,
    cx: AsyncApp,
}

impl SaveAsResetGuard {
    fn new(webview: &Entity<Webview>, cx: &AsyncApp) -> Self {
        Self {
            webview: Some(webview.downgrade()),
            cx: cx.clone(),
        }
    }

    fn disarm(&mut self) {
        self.webview = None;
    }

    fn reset_now(&mut self, cx: &mut AsyncApp) {
        if let Some(weak) = self.webview.take() {
            let fallback = default_download_dir_override();
            cx.update(|cx| {
                if let Some(webview) = weak.upgrade() {
                    webview.read(cx).set_next_download_path(&fallback);
                }
            });
        }
    }
}

impl Drop for SaveAsResetGuard {
    fn drop(&mut self) {
        if let Some(weak) = self.webview.take() {
            let fallback = default_download_dir_override();
            self.cx
                .spawn(async move |cx| {
                    cx.update(|cx| {
                        if let Some(webview) = weak.upgrade() {
                            webview.read(cx).set_next_download_path(&fallback);
                        }
                    });
                })
                .detach();
        }
    }
}

async fn wait_for_download(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (timeout, since_key, save_as) = parse_wait_for_download_params(params)?;
    let mut save_as_guard = if let Some(ref dest) = save_as {
        let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
        let _live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
        cx.update(|cx| ph.webview.read(cx).set_next_download_path(dest));
        Some(SaveAsResetGuard::new(&ph.webview, cx))
    } else {
        None
    };

    let (baseline_max, active_keys) = cx.update(|cx| {
        let downloads = crate::downloads::Downloads::global(cx);
        let list = downloads.read(cx).list();
        let max_key = list.max_key();
        let active: HashSet<u64> = list
            .items()
            .iter()
            .filter(|item| item.is_active())
            .map(|item| item.key)
            .collect();
        (max_key, active)
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Err(err) = acting(connection, cancel.as_ref(), cx) {
            if let Some(guard) = save_as_guard.as_mut() {
                guard.reset_now(cx);
            }
            return Err(err);
        }
        let found = cx.update(|cx| {
            let downloads = crate::downloads::Downloads::global(cx);
            let list = downloads.read(cx).list();
            for item in list.items() {
                let matches = match since_key {
                    Some(since) => item.key > since,
                    None => {
                        baseline_max.is_none_or(|max| item.key > max)
                            || active_keys.contains(&item.key)
                    }
                };
                if !matches {
                    continue;
                }
                match item.state {
                    DownloadState::Complete => {
                        let name = item.name();
                        let path = item.path.to_string_lossy().into_owned();
                        return Some((
                            item.key,
                            Ok(json!({
                                "key": item.key,
                                "name": name,
                                "url": item.url,
                                "path": path,
                                "state": "complete",
                                "received": item.received,
                                "total": item.total,
                                "text": format!("Downloaded {name} to {path} ({} bytes).", item.received),
                            })),
                        ));
                    }
                    DownloadState::Failed => {
                        return Some((
                            item.key,
                            Err(failed(format!("Download failed: {}.", item.name()))),
                        ));
                    }
                    DownloadState::Cancelled => {
                        return Some((
                            item.key,
                            Err(failed(format!("Download cancelled: {}.", item.name()))),
                        ));
                    }
                    DownloadState::InProgress | DownloadState::Paused => {}
                }
            }
            None
        });

        if let Some((matched_key, outcome)) = found {
            if let Some(guard) = save_as_guard.as_mut() {
                if !active_keys.contains(&matched_key) {
                    guard.disarm();
                } else {
                    guard.reset_now(cx);
                }
            }
            return outcome;
        }
        if std::time::Instant::now() >= deadline {
            if let Some(guard) = save_as_guard.as_mut() {
                guard.reset_now(cx);
            }
            return Err(failed("Timed out waiting for download."));
        }
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
}

#[derive(Debug, PartialEq)]
struct MouseParams {
    action: String,
    x: f64,
    y: f64,
    button: String,
    double: bool,
    delta_x: f64,
    delta_y: f64,
    modifiers: Vec<String>,
}

fn parse_mouse_params(params: &Value) -> Result<MouseParams, Error> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "click" | "move" | "down" | "up" | "wheel"))
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`action` must be one of: click, move, down, up, wheel.",
            )
        })?
        .to_string();
    let x = params
        .get("x")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`x` must be a finite number."))?;
    let y = params
        .get("y")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`y` must be a finite number."))?;
    let button = match params.get("button") {
        None | Some(Value::Null) => "left".to_string(),
        Some(Value::String(s)) if matches!(s.as_str(), "left" | "right" | "middle") => s.clone(),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`button` must be left, right, or middle.",
            ));
        }
    };
    let double = params
        .get("double")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let delta_x = match params.get("delta_x") {
        None | Some(Value::Null) => 0.0,
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| Error::new(code::BAD_REQUEST, "`delta_x` must be a finite number."))?,
    };
    let delta_y = match params.get("delta_y") {
        None | Some(Value::Null) => 0.0,
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| Error::new(code::BAD_REQUEST, "`delta_y` must be a finite number."))?,
    };
    let modifiers: Vec<String> = params
        .get("modifiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    Ok(MouseParams {
        action,
        x,
        y,
        button,
        double,
        delta_x,
        delta_y,
        modifiers,
    })
}

async fn mouse_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let mp = parse_mouse_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let tab = ph.tab;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;
    let bridge = ph.bridge;
    let target_for_receipt = ph.target.clone();
    let before_tabs = snapshot_space_tabs(connection, cx);
    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
    let action_label = mp.action.clone();
    let at = (mp.x, mp.y);
    points(
        connection,
        at,
        mp.action == "click" || mp.action == "down",
        cx,
    );
    let may_popup = mp.action == "click" || mp.action == "up";
    let before_popups = bridge.popup_requests();
    let button = mp.button.clone();
    off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .mouse_action(
                &mp.action,
                at,
                &mp.button,
                mp.double,
                (mp.delta_x, mp.delta_y),
                &mp.modifiers,
            )
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    let receipt = collect_action_receipt(
        connection,
        &target_for_receipt,
        &before_tabs,
        if !may_popup {
            PopupWatch::Never
        } else if button == "left" {
            popup_watch_counted(&bridge, before_popups)
        } else {
            PopupWatch::Linger
        },
        cx,
    )
    .await;
    let msg = format!("Mouse {action_label} at ({:.0}, {:.0}).", at.0, at.1);
    with_optional_snapshot(connection, tab, params, msg, receipt, cancel, cx).await
}

#[derive(Debug, PartialEq)]
enum DragEndpoint {
    Ref(String),
    Coords(f64, f64),
}

#[derive(Debug, PartialEq)]
struct DragParams {
    source: DragEndpoint,
    target: DragEndpoint,
    steps: usize,
}

fn parse_drag_endpoint(
    params: &Value,
    ref_key: &str,
    x_key: &str,
    y_key: &str,
) -> Result<DragEndpoint, Error> {
    if let Some(name) = params
        .get(ref_key)
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
    {
        return Ok(DragEndpoint::Ref(name.to_string()));
    }
    let x = params
        .get(x_key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let y = params
        .get(y_key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    match (x, y) {
        (Some(x), Some(y)) => Ok(DragEndpoint::Coords(x, y)),
        _ => Err(Error::new(
            code::BAD_REQUEST,
            format!("Provide either `{ref_key}` or finite `{x_key}` and `{y_key}`."),
        )),
    }
}

fn parse_drag_and_drop_params(params: &Value) -> Result<DragParams, Error> {
    let source = parse_drag_endpoint(params, "source_ref", "source_x", "source_y")?;
    let target = parse_drag_endpoint(params, "target_ref", "target_x", "target_y")?;
    let steps = params
        .get("steps")
        .and_then(Value::as_u64)
        .unwrap_or(10)
        .clamp(1, 50) as usize;
    Ok(DragParams {
        source,
        target,
        steps,
    })
}

fn lookup_ref_target(
    connection: u64,
    tab: u64,
    ref_name: &str,
    cx: &mut AsyncApp,
) -> Result<(String, RefTarget), Error> {
    let known = cx.update(|cx| {
        let agent = cx.global::<Agents>().agents.get(&connection)?;
        let refs = lock_refs(&agent.refs);
        let refs = refs.get(&tab)?;
        let entry = refs.nodes.get(ref_name)?;
        Some((refs.document.clone(), entry.target.clone()))
    });
    known.ok_or_else(|| {
        Error::new(
            code::STALE_REF,
            format!("There is no ref {ref_name} from your latest snapshot of this tab. Take a snapshot first."),
        )
    })
}

enum ResolvedDragEndpoint {
    Ref {
        document: String,
        ref_name: String,
        target: RefTarget,
    },
    Coords(f64, f64),
}

fn resolve_drag_point(
    page: &Page,
    bridge: &RendererBridge,
    endpoint: &ResolvedDragEndpoint,
) -> Result<(f64, f64), Error> {
    match endpoint {
        ResolvedDragEndpoint::Coords(x, y) => Ok((*x, *y)),
        ResolvedDragEndpoint::Ref {
            document,
            ref_name,
            target,
        } => {
            check_document(page, document, ref_name)?;
            match target {
                RefTarget::Renderer {
                    frame_id,
                    node_id,
                    frame_offset,
                } => {
                    let (x, y) = page
                        .renderer_node_center(bridge, frame_id, *node_id)
                        .map_err(trouble)?;
                    Ok((x + frame_offset.0, y + frame_offset.1))
                }
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page
                    .middle_of_in(child_session.as_deref(), *node)
                    .map_err(trouble),
            }
        }
    }
}

async fn drag_and_drop_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let dp = parse_drag_and_drop_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let tab = ph.tab;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;
    let bridge = Arc::clone(&ph.bridge);
    let target_for_receipt = ph.target.clone();
    let before_tabs = snapshot_space_tabs(connection, cx);

    let source = match dp.source {
        DragEndpoint::Ref(ref_name) => {
            let (document, target) = lookup_ref_target(connection, tab, &ref_name, cx)?;
            ResolvedDragEndpoint::Ref {
                document,
                ref_name,
                target,
            }
        }
        DragEndpoint::Coords(x, y) => ResolvedDragEndpoint::Coords(x, y),
    };
    let target = match dp.target {
        DragEndpoint::Ref(ref_name) => {
            let (document, target) = lookup_ref_target(connection, tab, &ref_name, cx)?;
            ResolvedDragEndpoint::Ref {
                document,
                ref_name,
                target,
            }
        }
        DragEndpoint::Coords(x, y) => ResolvedDragEndpoint::Coords(x, y),
    };

    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
    let (start, end) = match (&source, &target) {
        (ResolvedDragEndpoint::Coords(sx, sy), ResolvedDragEndpoint::Coords(tx, ty)) => {
            ((*sx, *sy), (*tx, *ty))
        }
        _ => {
            let target_id = ph.target.clone();
            let ffi = ph.ffi.clone();
            let bridge_bg = Arc::clone(&ph.bridge);
            let live_bg = live.clone();
            let outcome = off_main(cx, move || {
                let page = attach_to_act(&target_id, ffi, &live_bg)?;
                let start = resolve_drag_point(&page, &bridge_bg, &source)?;
                let end = resolve_drag_point(&page, &bridge_bg, &target)?;
                Ok((start, end))
            })
            .await;
            forget_if_stale(connection, tab, outcome, cx)?
        }
    };

    points(connection, start, true, cx);
    let steps = dp.steps;
    off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .drag_and_drop(start, end, steps)
            .map_err(trouble)
    })
    .await?;
    points(connection, end, false, cx);
    bridge.bump_dirty();
    let receipt = collect_action_receipt(
        connection,
        &target_for_receipt,
        &before_tabs,
        PopupWatch::Never,
        cx,
    )
    .await;
    let msg = format!(
        "Dragged from ({:.0}, {:.0}) to ({:.0}, {:.0}).",
        start.0, start.1, end.0, end.1
    );
    with_optional_snapshot(connection, tab, params, msg, receipt, cancel, cx).await
}

fn parse_hand_off_reason(params: &Value) -> Result<String, Error> {
    params
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`reason` explains why the person should take over.",
            )
        })
        .map(str::to_string)
}

async fn hand_off(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let reason = parse_hand_off_reason(params)?;
    let non_blocking = params
        .get("non_blocking")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    window
        .update(cx, |this, win, cx| {
            this.agent_handoff(space_id, reason.clone(), win, cx)
        })
        .map_err(|_| no_window())?;
    if non_blocking {
        let task_id = cx.update(|cx| {
            let agents = cx.global_mut::<Agents>();
            let tid = agents
                .agents
                .get(&connection)
                .and_then(|a| a.task_id.clone());
            if let Some(ref tid) = tid {
                if let Some(task) = agents.tasks.get_mut(tid) {
                    task.state = TaskState::HandedOff;
                    task.hand_off_reason = Some(reason.clone());
                }
            }
            tid
        });
        if let Some(tid) = task_id {
            return Ok(json!({
                "text": format!(
                    "Handed off task {tid} to the person (non-blocking). They can take over and \
                     you can later claim it again."
                ),
                "task_id": tid,
                "state": TaskState::HandedOff.as_str(),
            }));
        }
        return Ok(json!({
            "text": "Handed off to the person (non-blocking).",
            "state": TaskState::HandedOff.as_str(),
        }));
    }
    Ok(json!({
        "text": "Handed off to the person. Call `wait_for_control` or wait until they press Hand back.",
    }))
}

fn parse_wait_for_control_timeout(params: &Value) -> Duration {
    let timeout_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(300_000)
        .clamp(1_000, 600_000);
    Duration::from_millis(timeout_ms)
}

async fn wait_for_control(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let deadline = std::time::Instant::now() + parse_wait_for_control_timeout(params);
    loop {
        check_cancel(cancel.as_ref())?;
        cx.update(|cx| refuse_if_stopped_or_closed(connection, true, cx))?;
        let (window, space_id) = cx
            .update(|cx| workspace_of(connection, cx))
            .ok_or_else(no_window)?;
        let paused = window
            .update(cx, |this, _, _| this.agent_is_paused(space_id))
            .map_err(|_| no_window())?;
        if !paused {
            return Ok(json!({
                "text": "The person handed control back. Take a new snapshot before you go on.",
                "resumed": true,
            }));
        }
        if std::time::Instant::now() >= deadline {
            return Ok(json!({
                "text": "Timed out waiting for the person to hand control back.",
                "resumed": false,
            }));
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
}

async fn cdp_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let method = params
        .get("method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`method` must be a non-empty CDP method name such as \"Page.getLayoutMetrics\".",
            )
        })?
        .to_string();
    let cdp_params = match params.get("params") {
        None | Some(Value::Null) => json!({}),
        Some(obj @ Value::Object(_)) => obj.clone(),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`params` must be a JSON object.",
            ));
        }
    };
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let bridge = Arc::clone(&ph.bridge);
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let outcome = off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .cdp_raw(&method, cdp_params, Duration::from_secs(30))
            .map_err(trouble)
    })
    .await;
    bridge.bump_dirty();
    let res = outcome?;
    let text = serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string());
    Ok(json!({ "text": text, "result": res }))
}

#[derive(Debug, PartialEq)]
enum CookiesAction {
    Get {
        urls: Option<Vec<String>>,
    },
    Set {
        cookies: Vec<Value>,
    },
    Delete {
        name: String,
        url: Option<String>,
        domain: Option<String>,
        path: Option<String>,
    },
    Clear,
    ExportState,
    ImportState {
        state: Value,
    },
}

fn parse_cookies_params(params: &Value) -> Result<CookiesAction, Error> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`action` must be get, set, delete, clear, export_state, or import_state.",
            )
        })?;
    match action {
        "get" => {
            let urls = match params.get("urls") {
                None | Some(Value::Null) => None,
                Some(Value::Array(arr)) => {
                    let mut out = Vec::with_capacity(arr.len());
                    for item in arr {
                        let s = item
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                Error::new(
                                    code::BAD_REQUEST,
                                    "`urls` entries must be non-empty strings.",
                                )
                            })?;
                        out.push(s.to_string());
                    }
                    Some(out)
                }
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        "`urls` must be an array of URL strings.",
                    ));
                }
            };
            Ok(CookiesAction::Get { urls })
        }
        "set" => {
            let arr = params
                .get("cookies")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`cookies` array is required when `action` is \"set\".",
                    )
                })?;
            if arr.iter().any(|item| !item.is_object()) {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    "Every entry in `cookies` must be a JSON object.",
                ));
            }
            Ok(CookiesAction::Set {
                cookies: arr.clone(),
            })
        }
        "delete" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`name` is required when `action` is \"delete\".",
                    )
                })?
                .to_string();
            let opt_str = |key: &str| {
                params
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            Ok(CookiesAction::Delete {
                name,
                url: opt_str("url"),
                domain: opt_str("domain"),
                path: opt_str("path"),
            })
        }
        "clear" => Ok(CookiesAction::Clear),
        "export_state" => Ok(CookiesAction::ExportState),
        "import_state" => {
            let state = params
                .get("state")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`state` object is required when `action` is \"import_state\".",
                    )
                })?;
            Ok(CookiesAction::ImportState { state })
        }
        other => Err(Error::new(
            code::BAD_REQUEST,
            format!(
                "{other:?} is not valid for `action`. Use get, set, delete, clear, \
                 export_state, or import_state."
            ),
        )),
    }
}

async fn cookies_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let action = parse_cookies_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    match action {
        CookiesAction::Get { urls } => {
            let cookies = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .get_cookies(urls.as_deref())
                    .map_err(trouble)
            })
            .await?;
            let payload = json!({ "cookies": cookies });
            let text =
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
            Ok(json!({ "text": text, "cookies": cookies }))
        }
        CookiesAction::Set { cookies } => {
            let count = cookies.len();
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .set_cookies(&cookies)
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({ "text": format!("Set {count} cookie(s)."), "count": count }))
        }
        CookiesAction::Delete {
            name,
            url,
            domain,
            path,
        } => {
            let name_label = name.clone();
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .delete_cookies(&name, url.as_deref(), domain.as_deref(), path.as_deref())
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({ "text": format!("Deleted cookie {name_label:?}.") }))
        }
        CookiesAction::Clear => {
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .clear_cookies()
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({ "text": "Cleared all cookies." }))
        }
        CookiesAction::ExportState => {
            let state = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .export_storage_state()
                    .map_err(trouble)
            })
            .await?;
            let text = serde_json::to_string_pretty(&state).unwrap_or_else(|_| state.to_string());
            Ok(json!({ "text": text, "state": state }))
        }
        CookiesAction::ImportState { state } => {
            let summary = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .import_storage_state(&state)
                    .map_err(trouble)
            })
            .await?;
            let cookies_set = summary["cookies_set"].as_u64().unwrap_or(0);
            let ls_set = summary["local_storage_set"].as_u64().unwrap_or(0);
            Ok(json!({
                "text": format!("Imported {cookies_set} cookie(s) and {ls_set} localStorage item(s)."),
                "cookies_set": cookies_set,
                "local_storage_set": ls_set,
            }))
        }
    }
}

fn write_har_file(dest: PathBuf, har: &Value) -> Result<(PathBuf, usize), Error> {
    let serialized = serde_json::to_string_pretty(har)
        .map_err(|e| failed(format!("Could not serialize HAR: {e}")))?;
    let len = serialized.len();
    std::fs::write(&dest, serialized)
        .map_err(|e| failed(format!("Could not write HAR to {}: {e}", dest.display())))?;
    Ok((dest, len))
}

fn is_valid_pdf_file(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 4];
    file.read_exact(&mut header).is_ok() && &header == b"%PDF"
}

fn write_pdf_file(dest: &Path, bytes: &[u8]) -> Result<(), Error> {
    std::fs::write(dest, bytes)
        .map_err(|e| failed(format!("Could not write PDF to {}: {e}", dest.display())))
}

fn pdf_file_len(path: &Path) -> Result<u64, Error> {
    std::fs::metadata(path)
        .map(|m| m.len())
        .map_err(|e| failed(format!("PDF file not found at {}: {e}", path.display())))
}

async fn pdf_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`path` is required to save the PDF."))?;
    let path = validate_write_path(raw_path)?;
    let has_custom_opts = params.get("landscape").is_some_and(|v| !v.is_null())
        || params.get("print_background").is_some_and(|v| !v.is_null())
        || params.get("scale").is_some_and(|v| !v.is_null());
    let landscape = params
        .get("landscape")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let print_background = params
        .get("print_background")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let scale = params
        .get("scale")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .clamp(0.1, 2.0);

    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;

    let mut native_ok = false;
    if !has_custom_opts {
        let mut rx = BrowserWindow::register_pdf_waiter(path.clone());
        let p_clone = path.clone();
        cx.update(|cx| ph.webview.read(cx).print_to_pdf(&p_clone));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Err(err) = check_cancel(cancel.as_ref()) {
                BrowserWindow::cancel_pdf_waiter(&path);
                return Err(err);
            }
            match rx.try_recv() {
                Ok(Some(ok)) => {
                    native_ok = ok;
                    break;
                }
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        BrowserWindow::cancel_pdf_waiter(&path);
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(10))
                        .await;
                }
                Err(_) => break,
            }
        }
        if native_ok {
            let check_path = path.clone();
            let valid = off_main(cx, move || Ok(is_valid_pdf_file(&check_path))).await?;
            if !valid {
                native_ok = false;
            }
        }
    }

    if !native_ok {
        let dest = path.clone();
        off_main(cx, move || {
            let bytes = attach_to_act(&ph.target, ph.ffi, &live)?
                .print_to_pdf_cdp(landscape, print_background, scale)
                .map_err(trouble)?;
            if !bytes.starts_with(b"%PDF") {
                return Err(failed("PDF renderer returned invalid PDF data."));
            }
            write_pdf_file(&dest, &bytes)?;
            Ok(())
        })
        .await?;
    }

    let meta_path = path.clone();
    let meta_bytes = off_main(cx, move || pdf_file_len(&meta_path)).await?;
    Ok(json!({
        "text": format!("Saved PDF to {} ({meta_bytes} bytes).", path.display()),
        "path": path.to_string_lossy(),
        "bytes": meta_bytes,
    }))
}

async fn set_audio_muted_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let muted = params
        .get("muted")
        .and_then(Value::as_bool)
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`muted` must be a boolean."))?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let _live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let actual = cx.update(|cx| {
        let wv = ph.webview.read(cx);
        wv.set_audio_muted(muted);
        wv.is_audio_muted()
    });
    Ok(json!({
        "text": format!("Audio muted: {actual}."),
        "muted": actual,
        "tab": tab_name(ph.tab),
    }))
}

fn task_tabs_json(window: WindowHandle<BrowserWindow>, space_id: u64, cx: &mut App) -> Vec<Value> {
    window
        .update(cx, |this, _, cx| this.agent_tabs(Some(space_id), cx))
        .unwrap_or_default()
        .into_iter()
        .map(|tab| {
            json!({
                "id": tab_name(tab.id),
                "title": tab.title,
                "url": tab.url,
                "loading": tab.loading,
                "showing": tab.showing,
            })
        })
        .collect()
}

fn resolve_task_id_param(
    connection: u64,
    params: &Value,
    missing_code: &'static str,
    missing_msg: &str,
    cx: &mut AsyncApp,
) -> Result<String, Error> {
    if let Some(tid) = params
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(tid.to_string());
    }
    cx.update(|cx| {
        cx.global::<Agents>()
            .agents
            .get(&connection)
            .and_then(|a| a.task_id.clone())
    })
    .ok_or_else(|| Error::new(missing_code, missing_msg))
}

fn task_create(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let task_id = params
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(next_task_id);
    let label = params
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| task_id.clone());
    let (space_id, task_id_out) = cx.update(|cx| {
        if cx.global::<Agents>().tasks.contains(&task_id) {
            return Err(Error::new(
                code::FAILED,
                format!(
                    "Task {task_id:?} already exists. Use `task(action=\"claim\")` to attach to it."
                ),
            ));
        }
        detach_current_workspace(connection, cx);
        let (window, space_id) = workspace_or_new(connection, Some(label.clone()), None, cx)?;
        let sid = space_id.ok_or_else(|| {
            Error::new(
                code::FAILED,
                "Persistent tasks require an Orbit host window with Spaces.",
            )
        })?;
        let scope = guardrails_of(connection, cx);
        let agents = cx.global_mut::<Agents>();
        agents.tasks.insert(PersistentTask {
            task_id: task_id.clone(),
            label: label.clone(),
            window,
            space_id: sid,
            state: TaskState::Active,
            owner_connection: Some(connection),
            hand_off_reason: None,
            scope,
        });
        if let Some(agent) = agents.agents.get_mut(&connection) {
            agent.task_id = Some(task_id.clone());
        }
        hold_to_guardrails(connection, cx);
        Ok((sid, task_id))
    })?;
    Ok(json!({
        "text": format!("Created persistent task {task_id_out} (space {space_id})."),
        "task_id": task_id_out,
        "space_id": space_id.to_string(),
        "state": TaskState::Active.as_str(),
    }))
}

fn task_list(cx: &mut AsyncApp) -> Result<Value, Error> {
    let tasks_json: Vec<Value> = cx.update(|cx| {
        let live_set: HashSet<String> = cx
            .global::<Agents>()
            .tasks
            .values()
            .filter(|t| {
                t.window
                    .read(cx)
                    .ok()
                    .is_some_and(|w| w.has_controlled_space(t.space_id))
            })
            .map(|t| t.task_id.clone())
            .collect();
        cx.global_mut::<Agents>()
            .tasks
            .retain(|id, _| live_set.contains(id));

        let mut snapshot_tasks: Vec<PersistentTask> =
            cx.global::<Agents>().tasks.values().cloned().collect();
        snapshot_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        snapshot_tasks
            .into_iter()
            .map(|t| {
                let tabs = task_tabs_json(t.window, t.space_id, cx);
                json!({
                    "task_id": t.task_id,
                    "label": t.label,
                    "space_id": t.space_id.to_string(),
                    "state": t.state.as_str(),
                    "tabs": tabs,
                    "hand_off_reason": t.hand_off_reason,
                })
            })
            .collect()
    });
    let text = if tasks_json.is_empty() {
        "No persistent tasks.".to_string()
    } else {
        tasks_json
            .iter()
            .map(|t| {
                let id = t["task_id"].as_str().unwrap_or_default();
                let label = t["label"].as_str().unwrap_or_default();
                let state = t["state"].as_str().unwrap_or_default();
                let tab_count = t["tabs"].as_array().map_or(0, Vec::len);
                format!("- {id} ({label}; {state}; {tab_count} tab(s))")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(json!({ "text": text, "tasks": tasks_json }))
}

fn task_claim(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let task_id = params
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`task_id` is required when `action` is \"claim\".",
            )
        })?
        .to_string();
    let (space_id, tab_list) = cx.update(|cx| {
        let task = cx
            .global::<Agents>()
            .tasks
            .get(&task_id)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    code::FAILED,
                    format!("No persistent task {task_id:?} found."),
                )
            })?;
        if task.owner_connection.is_some_and(|other| {
            other != connection && cx.global::<Agents>().agents.contains_key(&other)
        }) {
            return Err(Error::new(
                code::FAILED,
                format!("Task {task_id:?} is currently owned by another active connection."),
            ));
        }
        let still_open = task
            .window
            .read(cx)
            .ok()
            .is_some_and(|w| w.has_controlled_space(task.space_id));
        if !still_open {
            cx.global_mut::<Agents>().tasks.remove(&task_id);
            return Err(Error::new(
                code::FAILED,
                format!("Task {task_id:?} is no longer open."),
            ));
        }
        inherit_task_guardrails(connection, &task_id, cx)?;
        let already_same_task = cx
            .global::<Agents>()
            .agents
            .get(&connection)
            .is_some_and(|a| {
                a.task_id.as_deref() == Some(task_id.as_str())
                    && a.window == Some(task.window)
                    && a.space_id == Some(task.space_id)
            });
        if !already_same_task {
            detach_current_workspace(connection, cx);
        }
        let agent_name = cx
            .global::<Agents>()
            .agents
            .get(&connection)
            .and_then(|a| a.name.clone())
            .unwrap_or_else(|| "An agent".to_string());
        let reclaimed = task
            .window
            .update(cx, |this, _, cx| {
                this.agent_reclaim_task_space(task.space_id, connection, agent_name, cx)
            })
            .unwrap_or(false);
        if !reclaimed {
            cx.global_mut::<Agents>().tasks.remove(&task_id);
            return Err(Error::new(
                code::FAILED,
                format!("Task {task_id:?} is no longer open."),
            ));
        }
        let agents = cx.global_mut::<Agents>();
        agents.fast_router.clear_tabs(connection);
        if let Some(t) = agents.tasks.get_mut(&task_id) {
            t.owner_connection = Some(connection);
            t.state = TaskState::Active;
            t.hand_off_reason = None;
        }
        if let Some(agent) = agents.agents.get_mut(&connection) {
            agent.window = Some(task.window);
            agent.space_id = Some(task.space_id);
            agent.claimed_user_space = false;
            agent.task_id = Some(task_id.clone());
            lock_refs(&agent.refs).clear();
        }
        sync_task_guardrails(connection, cx);
        hold_to_guardrails(connection, cx);
        let tabs = task_tabs_json(task.window, task.space_id, cx);
        Ok((task.space_id, tabs))
    })?;
    Ok(json!({
        "text": format!(
            "Claimed task {task_id} (space {space_id}, {} tab(s)).",
            tab_list.len()
        ),
        "task_id": task_id,
        "space_id": space_id.to_string(),
        "state": TaskState::Active.as_str(),
        "tabs": tab_list,
    }))
}

fn task_detach(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let task_id = resolve_task_id_param(
        connection,
        params,
        code::FAILED,
        "You are not attached to a persistent task.",
        cx,
    )?;
    let new_state = cx.update(|cx| {
        let (window, space_id, new_state) = {
            let agents = cx.global_mut::<Agents>();
            agents.fast_router.clear_tabs(connection);
            let task = agents.tasks.get_mut(&task_id).ok_or_else(|| {
                Error::new(
                    code::FAILED,
                    format!("No persistent task {task_id:?} found."),
                )
            })?;
            if task.owner_connection.is_some_and(|c| c != connection) {
                return Err(Error::new(
                    code::REFUSED,
                    format!("Task {task_id:?} is owned by another connection."),
                ));
            }
            task.owner_connection = None;
            if task.state == TaskState::Active {
                task.state = TaskState::Detached;
            }
            let info = (task.window, task.space_id, task.state);
            if let Some(agent) = agents
                .agents
                .get_mut(&connection)
                .filter(|a| a.task_id.as_deref() == Some(task_id.as_str()))
            {
                agent.window = None;
                agent.space_id = None;
                agent.task_id = None;
                lock_refs(&agent.refs).clear();
            }
            info
        };
        window
            .update(cx, |this, _, cx| {
                this.agent_detach_task_space(space_id, cx);
            })
            .ok();
        Ok(new_state)
    })?;
    Ok(json!({
        "text": format!("Detached from task {task_id}. Its space and tabs remain alive."),
        "task_id": task_id,
        "state": new_state.as_str(),
    }))
}

fn task_close(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let keep = parse_release_keep(params)?;
    let task_id = resolve_task_id_param(
        connection,
        params,
        code::BAD_REQUEST,
        "`task_id` is required when not currently attached to a task.",
        cx,
    )?;
    let removed = cx.update(|cx| {
        let agents = cx.global_mut::<Agents>();
        let task = agents.tasks.remove(&task_id);
        if let Some(owner) = task.as_ref().and_then(|t| t.owner_connection) {
            agents.fast_router.clear_tabs(owner);
            if let Some(agent) = agents
                .agents
                .get_mut(&owner)
                .filter(|a| a.task_id.as_deref() == Some(task_id.as_str()))
            {
                agent.window = None;
                agent.space_id = None;
                agent.claimed_user_space = false;
                agent.task_id = None;
                lock_refs(&agent.refs).clear();
                agent.live.end();
                agent.live = Live::new();
                let new_live = agent.live.clone();
                agents.fast_router.set_live(owner, new_live);
            }
        }
        task
    });
    let Some(task) = removed else {
        return Ok(json!({
            "text": format!("Task {task_id} is already closed."),
            "task_id": task_id,
            "closed": false,
            "destroyed": false,
            "kept_tabs": [],
            "closed_tabs": [],
        }));
    };
    let outcome = task
        .window
        .update(cx, |this, win, cx| {
            this.finish_agent_space(task.space_id, keep, false, win, cx)
        })
        .unwrap_or(FinishOutcome {
            destroyed: false,
            closed_tabs: Vec::new(),
            kept_tabs: Vec::new(),
        });
    let text = if outcome.destroyed {
        format!("Closed task {task_id} and its space.")
    } else {
        format!("Closed task {task_id}; space handed to the person.")
    };
    Ok(json!({
        "text": text,
        "task_id": task_id,
        "closed": outcome.destroyed,
        "destroyed": outcome.destroyed,
        "kept_tabs": outcome.kept_tabs.iter().map(|id| tab_name(*id)).collect::<Vec<_>>(),
        "closed_tabs": outcome.closed_tabs.iter().map(|id| tab_name(*id)).collect::<Vec<_>>(),
    }))
}

async fn task_tool(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`action` must be list, create, claim, detach, or close.",
            )
        })?;
    match action {
        "create" => task_create(connection, params, cx),
        "list" => task_list(cx),
        "claim" => task_claim(connection, params, cx),
        "detach" => task_detach(connection, params, cx),
        "close" => task_close(connection, params, cx),
        other => Err(Error::new(
            code::BAD_REQUEST,
            format!(
                "{other:?} is not valid for `action`. Use list, create, claim, detach, or close."
            ),
        )),
    }
}

#[derive(Debug)]
struct BatchParams {
    steps: Vec<(String, Value)>,
    stop_on_error: bool,
    then_snapshot: bool,
    mode: InputMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BatchChunk {
    Sequential(usize),
    Tx {
        step_indices: Vec<usize>,
        tab: u64,
        frame_id: String,
        fuse_snapshot: bool,
    },
}

fn parse_batch_params(params: &Value) -> Result<BatchParams, Error> {
    let batch_mode = parse_input_mode(params)?;
    let steps = params
        .get("steps")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`steps` must be a non-empty array of { \"tool\", \"args\" } objects.",
            )
        })?;
    let stop_on_error = params
        .get("stop_on_error")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let then_snapshot = params
        .get("then_snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Validate step shapes upfront.
    let mut parsed_steps: Vec<(String, Value)> = Vec::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        let tool = step
            .get("tool")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    format!("Step {} is missing a string `tool` name.", idx + 1),
                )
            })?;
        if tool == "batch" {
            return Err(Error::new(
                code::BAD_REQUEST,
                "Nested `batch` calls are not allowed.",
            ));
        }
        let mut args = match step.get("args") {
            None | Some(Value::Null) => json!({}),
            Some(obj @ Value::Object(_)) => obj.clone(),
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!("Step {} `args` must be an object.", idx + 1),
                ));
            }
        };
        if let Some(batch_mode_val) = params.get("mode").filter(|v| !v.is_null()) {
            if args.get("mode").is_none_or(Value::is_null) {
                args["mode"] = batch_mode_val.clone();
            }
        }
        parsed_steps.push((tool.to_string(), args));
    }

    Ok(BatchParams {
        steps: parsed_steps,
        stop_on_error,
        then_snapshot,
        mode: batch_mode,
    })
}

fn non_empty_trimmed(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn tx_step_target(
    tool: &str,
    args: &Value,
    tab: u64,
    batch_mode: InputMode,
    resolve_ref: &impl Fn(u64, &str) -> Option<String>,
) -> Option<String> {
    let effective_mode = match args.get("mode") {
        None | Some(Value::Null) => batch_mode,
        Some(_) => parse_input_mode(args).ok()?,
    };
    let eligible = match tool {
        "type" => {
            !args.get("submit").and_then(Value::as_bool).unwrap_or(false)
                && effective_mode != InputMode::Trusted
                && args.get("text").and_then(Value::as_str).is_some()
        }
        "select" => args
            .get("values")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty() && arr.iter().any(Value::is_string)),
        "scroll" => {
            args.get("direction").is_none_or(Value::is_null)
                && non_empty_trimmed(args.get("ref")).is_some()
        }
        "click" => {
            effective_mode == InputMode::Fast
                && matches!(
                    args.get("button").and_then(Value::as_str),
                    None | Some("left")
                )
                && !args.get("double").and_then(Value::as_bool).unwrap_or(false)
        }
        _ => false,
    };
    if !eligible {
        return None;
    }

    if let Some(ref_raw) = non_empty_trimmed(args.get("ref")) {
        let ref_name = ref_raw.trim_start_matches('@');
        return resolve_ref(tab, ref_name);
    }
    if tool != "scroll" && non_empty_trimmed(args.get("locator")).is_some() {
        let valid_nth = match args.get("nth") {
            None | Some(Value::Null) => true,
            Some(v) => v.is_u64(),
        };
        if valid_nth {
            return Some(String::new());
        }
    }
    None
}

fn partition_batch_steps(
    steps: &[(String, Value)],
    default_tab: Option<u64>,
    batch_mode: InputMode,
    then_snapshot: bool,
    guardrails: &Guardrails,
    resolve_ref: impl Fn(u64, &str) -> Option<String>,
) -> Vec<BatchChunk> {
    let mut chunks = Vec::new();
    let mut current_default_tab = default_tab;
    let mut run_indices: Vec<usize> = Vec::new();
    let mut run_key: Option<(u64, String)> = None;

    let flush_run = |chunks: &mut Vec<BatchChunk>,
                     run_indices: &mut Vec<usize>,
                     run_key: &mut Option<(u64, String)>,
                     is_final: bool| {
        let Some((tab, frame_id)) = run_key.take() else {
            return;
        };
        let can_fuse = then_snapshot && is_final && (frame_id.is_empty() || frame_id == "main");
        if run_indices.len() >= 2 || (run_indices.len() == 1 && can_fuse) {
            chunks.push(BatchChunk::Tx {
                step_indices: std::mem::take(run_indices),
                tab,
                frame_id,
                fuse_snapshot: can_fuse,
            });
        } else {
            for idx in run_indices.drain(..) {
                chunks.push(BatchChunk::Sequential(idx));
            }
        }
    };

    for (idx, (tool, args)) in steps.iter().enumerate() {
        if matches!(tool.as_str(), "open" | "switch_space" | "close_tab") {
            current_default_tab = None;
        }
        let candidate = if check_guardrails(guardrails, tool, args).is_ok() {
            match named_tab(args) {
                Ok(Some(t)) => Some(t),
                Ok(None) => current_default_tab,
                Err(_) => None,
            }
            .and_then(|tab| {
                tx_step_target(tool, args, tab, batch_mode, &resolve_ref)
                    .map(|frame_id| (tab, frame_id))
            })
        } else {
            None
        };

        match candidate {
            Some((tab, frame_id)) => {
                if run_key.as_ref() == Some(&(tab, frame_id.clone())) {
                    run_indices.push(idx);
                } else {
                    flush_run(&mut chunks, &mut run_indices, &mut run_key, false);
                    run_key = Some((tab, frame_id));
                    run_indices.push(idx);
                }
            }
            None => {
                flush_run(&mut chunks, &mut run_indices, &mut run_key, false);
                chunks.push(BatchChunk::Sequential(idx));
            }
        }
    }
    flush_run(&mut chunks, &mut run_indices, &mut run_key, true);
    chunks
}

fn renderer_step_error(step_resp: &Value, locator: Option<&str>) -> (String, String) {
    if step_resp["gone"].as_bool() == Some(true) {
        return (
            code::STALE_REF.to_string(),
            "That element is no longer on the page.".to_string(),
        );
    }
    if let Some(covered) = step_resp["covered"].as_str() {
        return (
            code::FAILED.to_string(),
            format!("Blocked by another element ({covered})."),
        );
    }
    if let Some(loc) = locator {
        let err = match classify_locate_failure(loc, step_resp) {
            LocateFailure::NotFound(e) | LocateFailure::Fatal(e) => e,
        };
        return (err.code, err.message);
    }
    let msg = step_resp["message"]
        .as_str()
        .or_else(|| step_resp["error"].as_str())
        .unwrap_or("Renderer step failed.")
        .to_string();
    let err_code = match step_resp["code"].as_str() {
        Some("invalid_locator" | "invalid_selector") => code::BAD_REQUEST,
        _ => code::FAILED,
    };
    (err_code.to_string(), msg)
}

enum TxChunkOutcome {
    FallbackAll,
    Executed {
        completed_count: usize,
        stopped_early: bool,
        fused_snapshot: Option<String>,
    },
}

struct TxStepPrepared {
    tool: String,
    payload: Value,
    label: String,
    locator: Option<String>,
    frame_offset: (f64, f64),
    is_click: bool,
}

#[allow(clippy::too_many_arguments)]
async fn execute_tx_chunk(
    connection: u64,
    tab: u64,
    frame_id: &str,
    fuse_snapshot: bool,
    stop_on_error: bool,
    chunk_steps: &[(usize, &(String, Value))],
    results: &mut Vec<Value>,
    lines: &mut Vec<String>,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<TxChunkOutcome, Error> {
    let guardrails = cx.update(|cx| guardrails_of(connection, cx));
    for (_, (tool, args)) in chunk_steps {
        check_guardrails(&guardrails, tool, args)?;
    }

    let ph = page_of(
        connection,
        &json!({ "tab": tab_name(tab) }),
        cancel.as_ref(),
        cx,
    )
    .await?;
    refuse_while_dialog_open(&ph.target)?;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;

    let mut prepared = Vec::with_capacity(chunk_steps.len());
    let mut doc_checks: Vec<(String, String)> = Vec::new();
    let mut seen_docs: HashSet<String> = HashSet::new();

    for (_, (tool, args)) in chunk_steps {
        let mut step_obj = serde_json::Map::new();
        step_obj.insert("op".into(), json!(tool));

        let (label, locator, frame_offset) =
            if let Some(ref_raw) = non_empty_trimmed(args.get("ref")) {
                let ref_name = ref_raw.trim_start_matches('@').to_string();
                let found = cx.update(|cx| {
                    let agent = cx.global::<Agents>().agents.get(&connection)?;
                    let refs = lock_refs(&agent.refs);
                    let refs = refs.get(&tab)?;
                    let entry = refs.nodes.get(&ref_name)?;
                    match &entry.target {
                        RefTarget::Renderer {
                            frame_id: f,
                            node_id,
                            frame_offset,
                        } if f == frame_id => Some((
                            refs.document.clone(),
                            *node_id,
                            *frame_offset,
                            entry.called.clone(),
                        )),
                        _ => None,
                    }
                });
                let Some((doc, node_id, frame_offset, called)) = found else {
                    return Ok(TxChunkOutcome::FallbackAll);
                };
                if seen_docs.insert(doc.clone()) {
                    doc_checks.push((doc, ref_name));
                }
                step_obj.insert("node_id".into(), json!(node_id));
                (called, None, frame_offset)
            } else if let Some(loc) = non_empty_trimmed(args.get("locator")) {
                step_obj.insert("locator".into(), json!(loc));
                if let Some(nth) = args.get("nth").and_then(Value::as_u64) {
                    step_obj.insert("nth".into(), json!(nth));
                }
                let strict = args.get("strict").and_then(Value::as_bool).unwrap_or(true);
                step_obj.insert("strict".into(), json!(strict));
                (
                    format!("the element matching {loc:?}"),
                    Some(loc.to_string()),
                    (0.0, 0.0),
                )
            } else {
                return Ok(TxChunkOutcome::FallbackAll);
            };

        match tool.as_str() {
            "type" => {
                let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
                let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
                step_obj.insert("text".into(), json!(text));
                step_obj.insert("clear".into(), json!(clear));
            }
            "select" => {
                let wanted: Vec<String> = args
                    .get("values")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                step_obj.insert("wanted".into(), json!(wanted));
            }
            "click" => {
                let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
                step_obj.insert("force".into(), json!(force));
                step_obj.insert("watch".into(), json!(true));
            }
            "scroll" => {}
            _ => return Ok(TxChunkOutcome::FallbackAll),
        }

        prepared.push(TxStepPrepared {
            tool: tool.clone(),
            payload: Value::Object(step_obj),
            label,
            locator,
            frame_offset,
            is_click: tool == "click",
        });
    }

    let snap_opts = snapshot::Options::default();
    let mut tx_params = json!({
        "steps": prepared.iter().map(|s| s.payload.clone()).collect::<Vec<_>>(),
        "stop_on_error": stop_on_error,
    });
    if fuse_snapshot {
        tx_params["then_extract"] = json!({
            "interactive": snap_opts.interactive,
            "scope": "viewport",
            "max_refs": snap_opts.max_refs,
        });
    }

    let prev_state = if fuse_snapshot {
        cx.update(|cx| {
            let agent = cx.global::<Agents>().agents.get(&connection)?;
            let refs = lock_refs(&agent.refs);
            let refs = refs.get(&tab)?;
            Some(PrevSnapshotState {
                document: refs.document.clone(),
                cdp_map: refs.node_to_ref.clone(),
                renderer_map: refs.renderer_refs.clone(),
                next_ref: refs.next_ref,
                last_text: None,
            })
        })
    } else {
        None
    };

    let has_click = prepared.iter().any(|s| s.is_click);
    let before_tabs = snapshot_space_tabs(connection, cx);
    let before_popups = ph.bridge.popup_requests();
    let target_for_receipt = ph.target.clone();
    let bridge = Arc::clone(&ph.bridge);
    let bridge_bg = Arc::clone(&ph.bridge);
    let frame_id_owned = frame_id.to_string();
    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;

    let outcome = off_main(cx, move || {
        let page = attach_to_act(&ph.target, ph.ffi, &live)?;
        for (doc, rname) in &doc_checks {
            check_document(&page, doc, rname)?;
        }
        let before_loader = page
            .cached_loader_id()
            .or_else(|| page.document().ok())
            .unwrap_or_default();
        let before_nav_seq = page.nav_seq();
        let target_frame = (!frame_id_owned.is_empty() && frame_id_owned != "main")
            .then_some(frame_id_owned.as_str());
        let resp = page
            .run_renderer_tx_with_frame(&bridge_bg, target_frame, &tx_params)
            .map_err(trouble)?;
        let navigated = resp["navigated"].as_bool() == Some(true);
        let went = if navigated {
            page.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
        } else {
            None
        };
        let stopped_early = resp["stopped_early"].as_bool() == Some(true);
        let fallback_from = resp["fallback_from"].as_u64();
        let extract_doc_dialog = if !stopped_early
            && fallback_from.is_none()
            && !navigated
            && resp
                .get("extract")
                .is_some_and(|e| e["ok"].as_bool() == Some(true))
        {
            let doc = page
                .cached_loader_id()
                .or_else(|| page.document().ok())
                .unwrap_or_default();
            let dlg = page.pending_dialog();
            Some((doc, dlg))
        } else {
            None
        };
        Ok((resp, went, extract_doc_dialog))
    })
    .await;

    let (resp, went, extract_doc_dialog) = forget_if_stale(connection, tab, outcome, cx)?;
    bridge.bump_dirty();

    let navigated = resp["navigated"].as_bool() == Some(true);
    let tx_results = resp["results"].as_array().cloned().unwrap_or_default();
    let completed_count = tx_results.len().min(prepared.len());
    let stopped_early = resp["stopped_early"].as_bool() == Some(true);
    let fallback_from = resp["fallback_from"].as_u64();

    if let (Some(lx), Some(ly)) = (
        resp["last_point"]["x"].as_f64(),
        resp["last_point"]["y"].as_f64(),
    ) {
        let offset = completed_count
            .checked_sub(1)
            .and_then(|i| prepared.get(i))
            .map_or((0.0, 0.0), |s| s.frame_offset);
        let last_was_click = completed_count
            .checked_sub(1)
            .and_then(|i| prepared.get(i))
            .is_some_and(|s| s.is_click);
        points(
            connection,
            (lx + offset.0, ly + offset.1),
            last_was_click,
            cx,
        );
    }

    let receipt = if has_click || navigated {
        collect_action_receipt(
            connection,
            &target_for_receipt,
            &before_tabs,
            if navigated {
                popup_watch_counted(&bridge, before_popups)
            } else {
                PopupWatch::Never
            },
            cx,
        )
        .await
    } else {
        None
    };

    for (local_idx, step_resp) in tx_results.iter().take(completed_count).enumerate() {
        let (global_idx, _) = chunk_steps[local_idx];
        let prep = &prepared[local_idx];
        if step_resp["ok"].as_bool() == Some(true) {
            let label = match (step_resp["role"].as_str(), step_resp["name"].as_str()) {
                (Some(role), Some(name)) if !name.is_empty() && prep.locator.is_some() => {
                    format!("the {role} \"{name}\"")
                }
                _ => prep.label.clone(),
            };
            let is_last_completed = local_idx + 1 == completed_count;
            let mut step_text = match prep.tool.as_str() {
                "type" => format!("Typed into {label}."),
                "select" => {
                    let chosen: Vec<&str> = step_resp["chosen"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    format!("Chose {} in {label}.", chosen.join(", "))
                }
                "scroll" => format!("Scrolled to {label}."),
                "click" => click_reply(
                    &label,
                    if is_last_completed {
                        went.as_deref()
                    } else {
                        None
                    },
                    false,
                ),
                _ => "Done.".to_string(),
            };
            let mut step_val = json!({ "text": step_text });
            if is_last_completed {
                if let Some((ref rval, ref note)) = receipt {
                    if !note.is_empty() {
                        step_text.push_str(note);
                        step_val["text"] = Value::String(step_text.clone());
                    }
                    step_val["receipt"] = rval.clone();
                }
            }
            let first_line = step_text.lines().next().unwrap_or("Done.");
            lines.push(format!("{}. {}: {}", global_idx + 1, prep.tool, first_line));
            results.push(json!({
                "tool": prep.tool,
                "ok": true,
                "result": step_val,
            }));
        } else {
            let (err_code, err_msg) = renderer_step_error(step_resp, prep.locator.as_deref());
            lines.push(format!(
                "{}. {} FAILED ({}): {}",
                global_idx + 1,
                prep.tool,
                err_code,
                err_msg
            ));
            results.push(json!({
                "tool": prep.tool,
                "ok": false,
                "error": {
                    "code": err_code,
                    "message": err_msg,
                },
            }));
        }
    }

    let resolved_frame_id = resp
        .get("frame_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(frame_id);
    let fused_snapshot = if let (Some(extract_val), Some((doc, dialog))) =
        (resp.get("extract"), extract_doc_dialog)
    {
        let extract = snapshot::RendererExtract::from_value(extract_val);
        if should_use_fused_batch_snapshot(extract.ok, extract.iframes.len()) {
            let url = extract.url.clone();
            let title = extract.title.clone();
            let frames = vec![snapshot::RendererFrameInput {
                frame_id: resolved_frame_id.to_string(),
                is_main: true,
                url: url.clone(),
                data: extract,
            }];
            let (prev_cdp_map, prev_renderer_map, next_ref_start) = match prev_state {
                Some(prev) if prev.document == doc => {
                    (Some(prev.cdp_map), Some(prev.renderer_map), prev.next_ref)
                }
                _ => (None, None, 1),
            };
            let (mut built, next_ref) = snapshot::build_from_renderer_with_options(
                &frames,
                snap_opts,
                prev_renderer_map.as_ref(),
                next_ref_start,
            );
            if built.refs.is_empty() {
                snapshot::note_load_state(&mut built, false);
            }
            let full_text = built.text;
            let heading = format!("{title}\n{url}");
            let cache_key: SnapshotCacheKey = (
                snap_opts.interactive,
                Scope::Viewport,
                None,
                None,
                snap_opts.compact,
                snap_opts.fold_lists,
                snap_opts.max_bytes,
            );
            let cached_epoch = bridge.dirty_epoch();
            let refs = cx.update(|cx| {
                cx.global::<Agents>()
                    .agents
                    .get(&connection)
                    .map(|agent| Arc::clone(&agent.refs))
            });
            let snap_text = if let Some(refs) = refs {
                commit_snapshot_refs(
                    &refs,
                    tab,
                    doc,
                    heading,
                    full_text.clone(),
                    full_text,
                    &built.refs,
                    next_ref,
                    built.folded,
                    prev_cdp_map,
                    prev_renderer_map,
                    cache_key,
                    cached_epoch,
                    dialog.as_ref(),
                )
                .0
            } else {
                format!("{heading}\n\n{full_text}")
            };
            Some(snap_text)
        } else {
            None
        }
    } else {
        None
    };

    let _ = fallback_from;
    Ok(TxChunkOutcome::Executed {
        completed_count,
        stopped_early,
        fused_snapshot,
    })
}

/// Fused main-frame extracts from `batch(then_snapshot: true)` only cover the
/// main document; pages with child iframes must fall back to a full multi-frame
/// `snapshot` so iframe content and refs are not dropped.
fn should_use_fused_batch_snapshot(extract_ok: bool, iframe_count: usize) -> bool {
    extract_ok && iframe_count == 0
}

#[allow(clippy::too_many_arguments)]
async fn run_sequential_step(
    connection: u64,
    idx: usize,
    step_tool: &str,
    step_args: &Value,
    stop_on_error: bool,
    results: &mut Vec<Value>,
    lines: &mut Vec<String>,
    cancel: &Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<bool, Error> {
    acting(connection, cancel.as_ref(), cx)?;
    match Box::pin(run(connection, step_tool, step_args, cancel.clone(), cx)).await {
        Ok(val) => {
            let step_text = val
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("Done.")
                .lines()
                .next()
                .unwrap_or("Done.");
            lines.push(format!("{}. {}: {}", idx + 1, step_tool, step_text));
            results.push(json!({
                "tool": step_tool,
                "ok": true,
                "result": val,
            }));
            Ok(false)
        }
        Err(err) => {
            if err.code == code::STOPPED
                || err.code == code::PAUSED
                || (err.code == code::REFUSED && err.message == "Cancelled.")
            {
                return Err(err);
            }
            lines.push(format!(
                "{}. {} FAILED ({}): {}",
                idx + 1,
                step_tool,
                err.code,
                err.message
            ));
            results.push(json!({
                "tool": step_tool,
                "ok": false,
                "error": {
                    "code": err.code,
                    "message": err.message,
                },
            }));
            Ok(stop_on_error)
        }
    }
}

async fn batch(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let BatchParams {
        steps: parsed_steps,
        stop_on_error,
        then_snapshot,
        mode: batch_mode,
    } = parse_batch_params(params)?;

    let (default_tab, guardrails) = cx.update(|cx| {
        let guardrails = guardrails_of(connection, cx);
        let default_tab = workspace_of(connection, cx)
            .and_then(|(window, space_id)| window.read(cx).ok()?.agent_tab(space_id, None));
        (default_tab, guardrails)
    });

    let chunks = cx.update(|cx| {
        let agent = cx.global::<Agents>().agents.get(&connection);
        partition_batch_steps(
            &parsed_steps,
            default_tab,
            batch_mode,
            then_snapshot,
            &guardrails,
            |tab, ref_name| {
                let refs = lock_refs(&agent?.refs);
                let refs = refs.get(&tab)?;
                match &refs.nodes.get(ref_name)?.target {
                    RefTarget::Renderer { frame_id, .. } => Some(frame_id.clone()),
                    RefTarget::Cdp { .. } => None,
                }
            },
        )
    });

    let mut results: Vec<Value> = Vec::with_capacity(parsed_steps.len());
    let mut lines: Vec<String> = Vec::with_capacity(parsed_steps.len());
    let mut stopped_early = false;
    let mut fused_snapshot: Option<String> = None;

    for chunk in chunks {
        match chunk {
            BatchChunk::Sequential(idx) => {
                let (ref step_tool, ref step_args) = parsed_steps[idx];
                if run_sequential_step(
                    connection,
                    idx,
                    step_tool,
                    step_args,
                    stop_on_error,
                    &mut results,
                    &mut lines,
                    &cancel,
                    cx,
                )
                .await?
                {
                    stopped_early = true;
                    break;
                }
            }
            BatchChunk::Tx {
                step_indices,
                tab,
                frame_id,
                fuse_snapshot,
            } => {
                let chunk_steps: Vec<(usize, &(String, Value))> = step_indices
                    .iter()
                    .map(|&idx| (idx, &parsed_steps[idx]))
                    .collect();
                acting(connection, cancel.as_ref(), cx)?;
                match execute_tx_chunk(
                    connection,
                    tab,
                    &frame_id,
                    fuse_snapshot,
                    stop_on_error,
                    &chunk_steps,
                    &mut results,
                    &mut lines,
                    cancel.clone(),
                    cx,
                )
                .await?
                {
                    TxChunkOutcome::FallbackAll => {
                        for &idx in &step_indices {
                            let (ref step_tool, ref step_args) = parsed_steps[idx];
                            if run_sequential_step(
                                connection,
                                idx,
                                step_tool,
                                step_args,
                                stop_on_error,
                                &mut results,
                                &mut lines,
                                &cancel,
                                cx,
                            )
                            .await?
                            {
                                stopped_early = true;
                                break;
                            }
                        }
                        if stopped_early {
                            break;
                        }
                    }
                    TxChunkOutcome::Executed {
                        completed_count,
                        stopped_early: tx_stopped,
                        fused_snapshot: snap,
                    } => {
                        if snap.is_some() {
                            fused_snapshot = snap;
                        }
                        if tx_stopped {
                            stopped_early = true;
                            break;
                        }
                        for &idx in step_indices.iter().skip(completed_count) {
                            let (ref step_tool, ref step_args) = parsed_steps[idx];
                            if run_sequential_step(
                                connection,
                                idx,
                                step_tool,
                                step_args,
                                stop_on_error,
                                &mut results,
                                &mut lines,
                                &cancel,
                                cx,
                            )
                            .await?
                            {
                                stopped_early = true;
                                break;
                            }
                        }
                        if stopped_early {
                            break;
                        }
                    }
                }
            }
        }
    }

    let mut summary = lines.join("\n");
    let mut out = json!({
        "text": summary,
        "steps": results,
    });

    if then_snapshot && !stopped_early {
        let snap_text = if let Some(text) = fused_snapshot {
            Some(text)
        } else {
            let snap = snapshot(connection, &json!({}), cancel, cx).await?;
            snap["text"].as_str().map(str::to_string)
        };
        if let Some(snap_text) = snap_text {
            summary.push_str("\n\n");
            summary.push_str(&snap_text);
            out["text"] = Value::String(summary);
            out["snapshot"] = Value::String(snap_text);
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locate_error(resp: Value) -> (bool, Error) {
        match classify_locate_failure("text=Learn more", &resp) {
            LocateFailure::NotFound(e) => (true, e),
            LocateFailure::Fatal(e) => (false, e),
        }
    }

    fn guarded(domains: Option<&[&str]>, read_only: bool) -> Guardrails {
        Guardrails {
            allowed_domains: domains
                .map(|domains| orbit_agent::scope::DomainAllowlist::parse(domains).unwrap()),
            read_only,
        }
    }

    #[test]
    fn renderer_exception_during_locate_is_a_failure_not_a_bad_locator() {
        let (not_found, err) = locate_error(json!({ "ok": false, "error": "Illegal invocation" }));
        assert!(!not_found);
        assert_eq!(err.code, code::FAILED);
        assert!(
            err.message.contains("Illegal invocation"),
            "{}",
            err.message
        );
        assert!(!err.message.contains("Invalid locator"), "{}", err.message);

        let (_, err) = locate_error(json!({ "ok": false }));
        assert_eq!(err.code, code::FAILED);
    }

    #[test]
    fn renderer_locate_codes_map_to_agent_errors() {
        let (not_found, err) = locate_error(json!({
            "ok": false, "code": "invalid_locator", "message": "Invalid or unsupported locator: x"
        }));
        assert!(!not_found);
        assert_eq!(err.code, code::BAD_REQUEST);
        assert_eq!(err.message, "Invalid or unsupported locator: x");

        let (_, err) = locate_error(json!({ "ok": false, "code": "invalid_selector" }));
        assert_eq!(err.code, code::BAD_REQUEST);

        let (not_found, err) = locate_error(json!({ "ok": false, "code": "not_found" }));
        assert!(not_found);
        assert_eq!(err.code, code::FAILED);

        let (not_found, err) = locate_error(json!({
            "ok": false, "code": "ambiguous", "count": 2,
            "candidates": [{ "role": "link", "name": "A" }, { "role": "link", "name": "B" }]
        }));
        assert!(!not_found);
        assert_eq!(err.code, code::FAILED);
        assert!(
            err.message.contains("matched 2 elements"),
            "{}",
            err.message
        );
    }

    #[test]
    fn without_guardrails_every_call_goes_through() {
        let open = Guardrails::default();
        for tool in orbit_agent::tools::TOOL_METAS {
            assert!(does(tool.name) || tool.name == "script" || tool.name == "spaces");
            assert!(check_guardrails(&open, tool.name, &json!({})).is_ok());
        }
        assert!(check_guardrails(&open, "navigate", &json!({ "url": "file:///etc" })).is_ok());
        assert!(check_guardrails(&open, "fetch", &json!({ "url": "https://x.net" })).is_ok());
    }

    #[test]
    fn read_only_refuses_acting_calls_and_batch_steps_alike() {
        let read_only = guarded(None, true);
        let refused = check_guardrails(&read_only, "click", &json!({ "ref": "e1" })).unwrap_err();
        assert_eq!(refused.code, code::REFUSED);
        assert!(check_guardrails(&read_only, "snapshot", &json!({})).is_ok());
        assert!(check_guardrails(&read_only, "navigate", &json!({ "url": "a.com" })).is_ok());
        // `batch` itself passes; `run` checks each step as it comes.
        assert!(check_guardrails(&read_only, "batch", &json!({ "steps": [] })).is_ok());
        assert!(check_guardrails(&read_only, "network", &json!({ "action": "mock" })).is_err());
        assert!(check_guardrails(&read_only, "network", &json!({})).is_ok());
        // `open` adopts its own guardrails and checks its address itself.
        assert!(check_guardrails(&read_only, "open", &json!({ "url": "x" })).is_ok());
    }

    #[test]
    fn allowed_domains_hold_navigate_fetch_and_cdp() {
        let scoped = guarded(Some(&["example.com"]), false);
        let go = |method: &str, params: Value| check_guardrails(&scoped, method, &params);
        assert!(go("navigate", json!({ "url": "www.example.com/a" })).is_ok());
        let refused = go("navigate", json!({ "url": "evil.net" })).unwrap_err();
        assert_eq!(refused.code, code::REFUSED);
        assert!(refused.message.contains("evil.net"));
        assert!(refused.message.contains("example.com"));
        assert!(go("navigate", json!({ "action": "back" })).is_ok());
        assert!(go("navigate", json!({ "url": "file:///etc/hosts" })).is_err());
        assert!(go("fetch", json!({ "url": "/api/items" })).is_ok());
        assert!(go("fetch", json!({ "url": "https://api.example.com/x" })).is_ok());
        assert!(go("fetch", json!({ "url": "https://evil.net/x" })).is_err());
        assert!(go("fetch", json!({ "url": "//evil.net/x" })).is_err());
        assert!(go("fetch", json!({ "url": "http:evil.net/x" })).is_err());
        let cdp = |url: &str| {
            go(
                "cdp",
                json!({ "method": "Page.navigate", "params": { "url": url } }),
            )
        };
        assert!(cdp("https://example.com/").is_ok());
        assert!(cdp("https://evil.net/").is_err());
        assert!(go("click", json!({ "ref": "e1" })).is_ok());
    }

    #[test]
    fn any_url_scheme_can_be_opened() {
        let open = |url: &str| web_address(&json!({ "url": url }));
        assert_eq!(
            open("https://example.com/a").unwrap(),
            "https://example.com/a"
        );
        assert_eq!(open("HTTP://Example.com").unwrap(), "HTTP://Example.com");
        assert_eq!(
            open("example.com/path").unwrap(),
            "https://example.com/path"
        );
        assert_eq!(open("localhost:3000").unwrap(), "http://localhost:3000");
        for allowed in [
            "file:///etc/passwd",
            "chrome://settings",
            "chrome-extension://abc/page.html",
            "javascript:alert(1)",
            "data:text/html,hi",
            "about:blank",
            "sedna://history",
            "orbit://history",
            "view-source:https://example.com/",
            "devtools://devtools/bundled/inspector.html",
            "blob:https://example.com/1234",
        ] {
            assert_eq!(open(allowed).unwrap(), allowed, "{allowed}");
        }
        assert_eq!(open("  ").unwrap_err().code, code::BAD_REQUEST);
    }

    #[test]
    fn all_tools_are_registered_and_described() {
        for tool in orbit_agent::tools::TOOL_METAS {
            if tool.name == "script" || tool.name == "spaces" {
                continue;
            }
            assert!(does(tool.name), "missing tool {}", tool.name);
            assert_ne!(
                doing(tool.name),
                "Working",
                "missing doing() label for {}",
                tool.name
            );
        }
    }

    #[test]
    fn every_page_hitting_tool_refuses_while_dialog_open() {
        for tool in [
            "read",
            "snapshot",
            "click",
            "type",
            "press",
            "scroll",
            "select",
            "hover",
            "wait",
            "screenshot",
            "eval",
            "fetch",
            "paste",
            "upload",
            "mouse",
            "drag_and_drop",
            "pdf",
            "navigate",
        ] {
            assert!(
                hits_page_while_dialog_open(tool, &json!({})),
                "{tool} should refuse while a JS dialog is open"
            );
        }
        assert!(hits_page_while_dialog_open(
            "cookies",
            &json!({ "action": "export_state" })
        ));
        assert!(hits_page_while_dialog_open(
            "cookies",
            &json!({ "action": "import_state" })
        ));
        assert!(!hits_page_while_dialog_open("cookies", &json!({})));
        for allowed in [
            "dialog",
            "tabs",
            "close_tab",
            "release",
            "spaces",
            "downloads",
            "wait_for_download",
            "hand_off",
            "wait_for_control",
            "task",
            "switch_space",
            "take_over",
            "console",
            "network",
            "set_audio_muted",
            "open",
            "batch",
            "script",
        ] {
            assert!(
                !hits_page_while_dialog_open(allowed, &json!({})),
                "{allowed} must remain allowed while a JS dialog is open"
            );
        }
    }

    #[test]
    fn a_tab_is_named_by_its_number() {
        assert_eq!(named_tab(&json!({ "tab": "t14" })).unwrap(), Some(14));
        assert_eq!(named_tab(&json!({ "tab": "w2-t7" })).unwrap(), Some(7));
        assert_eq!(named_tab(&json!({})).unwrap(), None);
        assert_eq!(
            named_tab(&json!({ "tab": "seven" })).unwrap_err().code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn phase1_tools_are_registered_and_described() {
        for tool in [
            "batch",
            "eval",
            "fetch",
            "console",
            "network",
            "dialog",
            "paste",
            "hand_off",
            "wait_for_control",
        ] {
            assert!(does(tool), "missing tool {tool}");
            assert_ne!(doing(tool), "Working", "missing doing() label for {tool}");
        }
    }

    #[test]
    fn batch_validates_steps_and_rejects_nesting() {
        assert_eq!(
            parse_batch_params(&json!({})).unwrap_err().code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [{ "args": {} }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [{ "tool": "" }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [{ "tool": "batch", "args": {} }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [{ "tool": "click", "args": [1, 2] }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );

        let parsed = parse_batch_params(&json!({
            "steps": [
                { "tool": "click" },
                { "tool": "type", "args": null },
                { "tool": "press", "args": { "key": "Enter" } }
            ],
            "stop_on_error": false,
            "then_snapshot": true,
        }))
        .unwrap();
        assert!(!parsed.stop_on_error);
        assert!(parsed.then_snapshot);
        assert_eq!(parsed.steps.len(), 3);
        assert_eq!(parsed.steps[0], ("click".into(), json!({})));
        assert_eq!(parsed.steps[1], ("type".into(), json!({})));
        assert_eq!(parsed.steps[2], ("press".into(), json!({ "key": "Enter" })));
    }

    #[test]
    fn phase1_and_phase2_param_validation_and_clamping() {
        // eval
        assert_eq!(
            parse_eval_params(&json!({ "expression": "   " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let (expr, dur) = parse_eval_params(&json!({ "expression": "1+1" })).unwrap();
        assert_eq!(expr, "1+1");
        assert_eq!(dur, Duration::from_millis(10_000));
        assert_eq!(
            parse_eval_params(&json!({ "expression": "1", "timeout_ms": 5 }))
                .unwrap()
                .1,
            Duration::from_millis(100)
        );
        assert_eq!(
            parse_eval_params(&json!({ "expression": "1", "timeout_ms": 999_999 }))
                .unwrap()
                .1,
            Duration::from_millis(60_000)
        );

        // fetch
        assert_eq!(
            parse_fetch_params(&json!({ "url": "  " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        match parse_fetch_params(&json!({
            "url": "  https://api.example.com/v1  ",
            "save_as": "",
        }))
        .unwrap()
        {
            FetchParams::Single {
                url,
                method,
                headers,
                body,
                save_as,
            } => {
                assert_eq!(url, "https://api.example.com/v1");
                assert_eq!(method, "GET");
                assert_eq!(headers, json!({}));
                assert_eq!(body, None);
                assert_eq!(save_as, None);
            }
            other => panic!("expected Single, got {other:?}"),
        }

        // console & network log params
        assert_eq!(parse_log_params(&json!({})), (false, 50));
        assert_eq!(
            parse_log_params(&json!({ "clear": true, "limit": 0 })),
            (true, 1)
        );
        assert_eq!(parse_log_params(&json!({ "limit": 999 })), (false, 200));

        // dialog
        assert_eq!(parse_dialog_params(&json!({})), (true, None));
        assert_eq!(
            parse_dialog_params(&json!({ "accept": false, "prompt_text": "hi" })),
            (false, Some("hi".into()))
        );

        // paste
        assert_eq!(
            parse_paste_params(&json!({})).unwrap_err().code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_paste_params(&json!({ "text": "", "html": "<b>hi</b>" })).unwrap(),
            ("".into(), Some("<b>hi</b>".into()))
        );

        // hand_off
        assert_eq!(
            parse_hand_off_reason(&json!({ "reason": "  " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_hand_off_reason(&json!({ "reason": "  Solve CAPTCHA  " })).unwrap(),
            "Solve CAPTCHA"
        );

        // wait_for_control
        assert_eq!(
            parse_wait_for_control_timeout(&json!({})),
            Duration::from_millis(300_000)
        );
        assert_eq!(
            parse_wait_for_control_timeout(&json!({ "timeout_ms": 10 })),
            Duration::from_millis(1_000)
        );
        assert_eq!(
            parse_wait_for_control_timeout(&json!({ "timeout_ms": 10_000_000 })),
            Duration::from_millis(600_000)
        );
    }

    #[test]
    fn take_over_is_registered_and_validates_params() {
        assert!(does("take_over"));
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(doing("take_over"), "Taking over window");
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            assert_eq!(doing("take_over"), "正在接管窗口");
        });

        assert_eq!(
            parse_take_over_params(&json!({})).unwrap_err().code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_take_over_params(&json!({ "reason": "   \n\t  " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let parsed = parse_take_over_params(&json!({
            "reason": "  Inspect\n\tthe   open\tpage  ",
            "space": "  ",
        }))
        .unwrap();
        assert_eq!(parsed.reason, "Inspect the open page");
        assert_eq!(parsed.space_filter, None);
        assert_eq!(parsed.window_number, None);
        assert_eq!(parsed.tab_id, None);

        let long_reason = "a".repeat(250);
        let capped = parse_take_over_params(&json!({
            "reason": long_reason,
            "space": "  Personal  ",
            "space_id": "  42  ",
            "window_id": "w2",
            "tab_id": "t7",
        }))
        .unwrap();
        assert_eq!(capped.reason.chars().count(), 200);
        assert_eq!(capped.space_filter.as_deref(), Some("42"));
        assert_eq!(capped.window_number, Some(2));
        assert_eq!(capped.tab_id, Some(7));

        assert_eq!(
            parse_take_over_params(&json!({ "reason": "Test", "window_id": "bad" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_take_over_params(&json!({ "reason": "Test", "tab_id": "bad" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn release_keep_parses_all_variants_and_legacy_close() {
        assert!(matches!(parse_release_keep(&json!({})), Ok(Keep::None)));
        assert!(matches!(
            parse_release_keep(&json!({ "close": true })),
            Ok(Keep::None)
        ));
        assert!(matches!(
            parse_release_keep(&json!({ "close": false })),
            Ok(Keep::All)
        ));
        assert!(matches!(
            parse_release_keep(&json!({ "keep": "all" })),
            Ok(Keep::All)
        ));
        assert!(matches!(
            parse_release_keep(&json!({ "keep": "ALL" })),
            Ok(Keep::All)
        ));
        assert!(matches!(
            parse_release_keep(&json!({ "keep": [] })),
            Ok(Keep::None)
        ));
        match parse_release_keep(&json!({ "keep": ["t4", "w1-t12"] })).unwrap() {
            Keep::Tabs(set) => {
                assert_eq!(set.len(), 2);
                assert!(set.contains(&4));
                assert!(set.contains(&12));
            }
            _ => panic!("expected Keep::Tabs"),
        }
        assert_eq!(
            parse_release_keep(&json!({ "keep": "none" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_release_keep(&json!({ "keep": ["not-a-tab"] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn parse_release_present_defaults_to_notify_and_validates_values() {
        use crate::browser::DeliverPresent;
        assert_eq!(
            parse_release_present(&json!({})).unwrap(),
            DeliverPresent::Notify
        );
        assert_eq!(
            parse_release_present(&json!({ "present": "NOTIFY" })).unwrap(),
            DeliverPresent::Notify
        );
        assert_eq!(
            parse_release_present(&json!({ "present": "switch" })).unwrap(),
            DeliverPresent::Switch
        );
        assert_eq!(
            parse_release_present(&json!({ "present": "silent" })).unwrap(),
            DeliverPresent::Silent
        );
        assert_eq!(
            parse_release_present(&json!({ "present": "loud" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_release_present(&json!({ "present": 42 }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn parse_release_name_trims_and_ignores_blank() {
        assert_eq!(parse_release_name(&json!({})).unwrap(), None);
        assert_eq!(parse_release_name(&json!({ "name": "   " })).unwrap(), None);
        assert_eq!(
            parse_release_name(&json!({ "name": "  Order Review  " })).unwrap(),
            Some("Order Review".to_string())
        );
        assert_eq!(
            parse_release_name(&json!({ "name": 123 }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn format_release_text_distinguishes_disposed_delivered_and_detached() {
        assert_eq!(format_release_text(false, true, &[]), "Done. Space closed.");
        assert_eq!(
            format_release_text(false, false, &[4]),
            "Done. Space handed to the person (kept t4)."
        );
        assert_eq!(
            format_release_text(true, false, &[]),
            "Done. Detached from space."
        );
    }

    #[test]
    fn phase7a_tools_are_registered_and_described() {
        for tool in [
            "upload",
            "downloads",
            "wait_for_download",
            "mouse",
            "drag_and_drop",
        ] {
            assert!(does(tool), "missing tool {tool}");
            assert_ne!(doing(tool), "Working", "missing doing() label for {tool}");
        }
    }

    #[test]
    fn upload_validates_files_and_allows_empty_clear() {
        assert_eq!(
            parse_upload_files(&json!({})).unwrap_err().code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_upload_files(&json!({ "files": [] })).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_upload_files(&json!({ "files": [""] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_upload_files(&json!({ "files": ["/nonexistent-orbit-upload-test-file.txt"] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        // Directory is rejected as non-file.
        let dir = std::env::temp_dir();
        assert_eq!(
            parse_upload_files(&json!({ "files": [dir.to_string_lossy()] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        // Existing regular file succeeds and is canonicalized.
        let file = dir.join(format!("orbit-upload-test-{}.txt", std::process::id()));
        std::fs::write(&file, b"hello").unwrap();
        let parsed = parse_upload_files(&json!({ "files": [file.to_string_lossy()] })).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0],
            std::fs::canonicalize(&file).unwrap().to_string_lossy()
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn wait_for_download_validates_save_as_and_clamps_timeout() {
        let (dur, since, save) = parse_wait_for_download_params(&json!({})).unwrap();
        assert_eq!(dur, Duration::from_millis(30_000));
        assert_eq!(since, None);
        assert_eq!(save, None);

        let (dur_low, _, _) = parse_wait_for_download_params(&json!({ "timeout_ms": 5 })).unwrap();
        assert_eq!(dur_low, Duration::from_millis(100));
        let (dur_high, since, save) = parse_wait_for_download_params(&json!({
            "timeout_ms": 999_999,
            "since_key": 7,
            "save_as": "/tmp/report.csv",
        }))
        .unwrap();
        assert_eq!(dur_high, Duration::from_millis(110_000));
        assert_eq!(since, Some(7));
        assert_eq!(save, Some(PathBuf::from("/tmp/report.csv")));

        for bad in ["", "   "] {
            assert_eq!(
                parse_wait_for_download_params(&json!({ "save_as": bad }))
                    .unwrap_err()
                    .code,
                code::BAD_REQUEST,
                "expected BAD_REQUEST for save_as={bad:?}"
            );
        }
        let (_, _, save_rel) =
            parse_wait_for_download_params(&json!({ "save_as": "../escape.txt" })).unwrap();
        assert_eq!(save_rel, Some(PathBuf::from("../escape.txt")));
    }

    #[test]
    fn press_combo_shortcut_and_actions() {
        // Browser-like combos are accepted.
        let (k, mods, act) = parse_press_params(&json!({ "key": "Meta+w" })).unwrap();
        assert_eq!(k, "w");
        assert_eq!(mods, vec!["meta"]);
        assert_eq!(act, "press");

        let (k, mods, act) = parse_press_params(&json!({ "key": "ControlOrMeta+Tab" })).unwrap();
        assert_eq!(k, "Tab");
        assert_eq!(mods, vec!["meta"]);
        assert_eq!(act, "press");

        // Invalid action
        assert_eq!(
            parse_press_params(&json!({ "key": "Enter", "action": "hold" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        // Allowed combos & actions
        let (k, mods, act) =
            parse_press_params(&json!({ "key": "Shift+ArrowDown", "action": "down" })).unwrap();
        assert_eq!(k, "ArrowDown");
        assert_eq!(mods, vec!["shift"]);
        assert_eq!(act, "down");

        let (k, mods, act) = parse_press_params(&json!({ "key": "ControlOrMeta+a" })).unwrap();
        assert_eq!(k, "a");
        assert_eq!(mods, vec!["meta"]);
        assert_eq!(act, "press");
        assert_eq!(describe_key_combo(&k, &mods), "Meta+A");
    }

    #[test]
    fn mouse_and_drag_and_drop_param_parsing() {
        assert_eq!(
            parse_mouse_params(&json!({ "action": "nope", "x": 1, "y": 2 }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_mouse_params(&json!({ "action": "click", "x": 1 }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_mouse_params(&json!({ "action": "click", "x": 10, "y": 20, "button": "side" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let m = parse_mouse_params(&json!({
            "action": "wheel",
            "x": 120.5,
            "y": 240.0,
            "delta_x": -10,
            "delta_y": 300,
            "modifiers": ["shift"],
        }))
        .unwrap();
        assert_eq!(m.action, "wheel");
        assert_eq!((m.x, m.y), (120.5, 240.0));
        assert_eq!(m.button, "left");
        assert_eq!((m.delta_x, m.delta_y), (-10.0, 300.0));
        assert_eq!(m.modifiers, vec!["shift"]);

        // drag_and_drop
        assert_eq!(
            parse_drag_and_drop_params(&json!({ "source_ref": "e1" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_drag_and_drop_params(&json!({ "source_x": 10, "target_ref": "e2" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let d = parse_drag_and_drop_params(&json!({
            "source_ref": "@e1",
            "target_x": 300,
            "target_y": 400,
            "steps": 999,
        }))
        .unwrap();
        assert_eq!(d.source, DragEndpoint::Ref("e1".into()));
        assert_eq!(d.target, DragEndpoint::Coords(300.0, 400.0));
        assert_eq!(d.steps, 50);
    }

    #[test]
    fn phase7b_7c_tools_are_registered_and_described() {
        for tool in ["cdp", "cookies", "pdf", "set_audio_muted", "task"] {
            assert!(does(tool), "missing tool {tool}");
            assert_ne!(doing(tool), "Working", "missing doing() label for {tool}");
        }
    }

    #[test]
    fn validate_write_path_allows_any_non_empty_path() {
        assert_eq!(validate_write_path("").unwrap_err().code, code::BAD_REQUEST);
        assert_eq!(
            validate_write_path("   ").unwrap_err().code,
            code::BAD_REQUEST
        );
        for path in [
            "../escape.pdf",
            "/tmp/../etc/passwd",
            "/etc/hosts",
            "/private/etc/hosts",
            "/System/Library/test.pdf",
            "/usr/local/bin/evil",
            "/bin/sh",
            "/sbin/reboot",
            "/tmp/orbit-safe-output.pdf",
        ] {
            assert_eq!(
                validate_write_path(path).unwrap(),
                PathBuf::from(path),
                "expected Ok for {path}"
            );
        }
    }

    #[test]
    fn parse_wait_params_supports_selector_states_and_function() {
        let w = parse_wait_params(&json!({
            "for": "selector",
            "value": "#ready",
            "state": "visible",
            "timeout_ms": 5000,
        }))
        .unwrap();
        assert_eq!(w.what, Wait::SelectorState(SelectorState::Visible));
        assert_eq!(w.value, "#ready");
        assert_eq!(w.timeout, Duration::from_millis(5000));

        let w_det = parse_wait_params(&json!({
            "for": "selector",
            "value": "#gone",
            "state": "detached",
        }))
        .unwrap();
        assert_eq!(w_det.what, Wait::SelectorState(SelectorState::Detached));

        let w_fn = parse_wait_params(&json!({
            "for": "function",
            "value": "(x) => x === 42",
            "arg": 42,
        }))
        .unwrap();
        assert_eq!(w_fn.what, Wait::Function);
        assert_eq!(w_fn.arg, json!(42));

        assert_eq!(
            parse_wait_params(&json!({
                "for": "selector",
                "value": "#a",
                "state": "bogus",
            }))
            .unwrap_err()
            .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_wait_params(&json!({ "for": "function" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn parse_cookies_params_validates_all_actions() {
        assert_eq!(
            parse_cookies_params(&json!({ "action": "get", "urls": ["https://example.com"] }))
                .unwrap(),
            CookiesAction::Get {
                urls: Some(vec!["https://example.com".into()])
            }
        );
        assert_eq!(
            parse_cookies_params(&json!({
                "action": "set",
                "cookies": [{ "name": "sid", "value": "abc", "url": "https://example.com" }]
            }))
            .unwrap(),
            CookiesAction::Set {
                cookies: vec![
                    json!({ "name": "sid", "value": "abc", "url": "https://example.com" })
                ]
            }
        );
        assert_eq!(
            parse_cookies_params(&json!({
                "action": "delete",
                "name": "sid",
                "domain": "example.com"
            }))
            .unwrap(),
            CookiesAction::Delete {
                name: "sid".into(),
                url: None,
                domain: Some("example.com".into()),
                path: None,
            }
        );
        assert_eq!(
            parse_cookies_params(&json!({ "action": "clear" })).unwrap(),
            CookiesAction::Clear
        );
        assert_eq!(
            parse_cookies_params(&json!({ "action": "export_state" })).unwrap(),
            CookiesAction::ExportState
        );
        assert_eq!(
            parse_cookies_params(&json!({
                "action": "import_state",
                "state": { "cookies": [], "origins": [] }
            }))
            .unwrap(),
            CookiesAction::ImportState {
                state: json!({ "cookies": [], "origins": [] })
            }
        );
        assert_eq!(
            parse_cookies_params(&json!({ "action": "delete" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_cookies_params(&json!({ "action": "unknown" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn parse_network_params_handles_all_actions() {
        assert_eq!(
            parse_network_params(&json!({})).unwrap(),
            NetworkAction::List {
                clear: false,
                limit: 50
            }
        );
        assert_eq!(
            parse_network_params(&json!({ "action": "body", "request_id": "req-42" })).unwrap(),
            NetworkAction::Body {
                request_id: "req-42".into()
            }
        );
        assert_eq!(
            parse_network_params(&json!({ "action": "har", "save_as": "/tmp/out.har" })).unwrap(),
            NetworkAction::Har {
                save_as: Some(PathBuf::from("/tmp/out.har"))
            }
        );
        assert_eq!(
            parse_network_params(&json!({ "action": "har", "save_as": "/etc/out.har" })).unwrap(),
            NetworkAction::Har {
                save_as: Some(PathBuf::from("/etc/out.har"))
            }
        );
        assert_eq!(
            parse_network_params(&json!({ "action": "block", "urls": ["*/ads/*"] })).unwrap(),
            NetworkAction::Block {
                urls: vec!["*/ads/*".into()]
            }
        );
        let mocked = parse_network_params(&json!({
            "action": "mock",
            "rules": [{
                "url_pattern": "*/api/*",
                "status": 200,
                "headers": { "Content-Type": "application/json" },
                "body": "{\"ok\":true}"
            }]
        }))
        .unwrap();
        match mocked {
            NetworkAction::Mock { rules } => {
                assert_eq!(rules.len(), 1);
                assert_eq!(rules[0].url_pattern, "*/api/*");
                assert_eq!(rules[0].status, 200);
                assert_eq!(rules[0].body, "{\"ok\":true}");
                assert_eq!(
                    rules[0].headers,
                    vec![("Content-Type".into(), "application/json".into())]
                );
            }
            other => panic!("expected Mock, got {other:?}"),
        }
        assert_eq!(
            parse_network_params(&json!({ "action": "clear_rules" })).unwrap(),
            NetworkAction::ClearRules
        );
    }

    #[test]
    fn task_registry_lifecycle_transitions() {
        let mut reg: super::super::TaskRegistry<u64> = super::super::TaskRegistry::default();
        reg.insert(PersistentTask {
            task_id: "t-persist".into(),
            label: "Persist".into(),
            window: 1,
            space_id: 99,
            state: TaskState::Active,
            owner_connection: Some(10),
            hand_off_reason: None,
            scope: Guardrails::default(),
        });
        assert_eq!(reg.len(), 1);
        assert!(reg.contains("t-persist"));
        {
            let t = reg.get_mut("t-persist").unwrap();
            t.owner_connection = None;
            t.state = TaskState::Detached;
        }
        assert_eq!(reg.get("t-persist").unwrap().state, TaskState::Detached);
        {
            let t = reg.get_mut("t-persist").unwrap();
            t.state = TaskState::HandedOff;
            t.hand_off_reason = Some("Complete 2FA".into());
        }
        assert_eq!(reg.get("t-persist").unwrap().state, TaskState::HandedOff);
        assert_eq!(
            reg.get("t-persist").unwrap().hand_off_reason.as_deref(),
            Some("Complete 2FA")
        );
        let removed = reg.remove("t-persist").unwrap();
        assert_eq!(removed.space_id, 99);
        assert_eq!(reg.len(), 0);
    }

    #[test]
    fn per_tab_lock_serializes_same_tab_and_allows_different_tabs() {
        let lock_a1 = tab_lock(900_001);
        let lock_a2 = tab_lock(900_001);
        let lock_b = tab_lock(900_002);

        assert!(Arc::ptr_eq(&lock_a1, &lock_a2));
        assert!(!Arc::ptr_eq(&lock_a1, &lock_b));

        let guard_a = lock_a1.try_lock().expect("first lock on tab A succeeds");
        assert!(
            lock_a2.try_lock().is_none(),
            "second lock on same tab A must block/fail try_lock"
        );
        let guard_b = lock_b
            .try_lock()
            .expect("concurrent lock on different tab B succeeds");

        drop(guard_a);
        drop(guard_b);
        assert!(lock_a2.try_lock().is_some());

        evict_tab_lock(900_001);
        evict_tab_lock(900_002);
        let lock_a3 = tab_lock(900_001);
        assert!(!Arc::ptr_eq(&lock_a1, &lock_a3));
        evict_tab_lock(900_001);
    }

    #[test]
    fn live_cancel_flag_causes_check_to_return_cancelled() {
        let cancel = Arc::new(AtomicBool::new(false));
        let live = Live::new().with_cancel(Arc::clone(&cancel));
        assert!(live.check().is_ok());
        assert!(live.cancel_flag().is_some());
        cancel.store(true, Ordering::SeqCst);
        let err = live.check().unwrap_err();
        assert_eq!(err.code, code::REFUSED);
        assert_eq!(err.message, "Cancelled.");
    }

    #[test]
    fn resolve_switch_space_target_validates_before_mutating() {
        let sample = || {
            vec![crate::prefs::SavedSpace {
                id: 7,
                name: " Work ".to_string(),
                icon: String::new(),
                theme: crate::style::SpaceTheme {
                    colors: Vec::new(),
                    intensity: 0.0,
                    grain: false,
                },
                pins: Vec::new(),
                favorites: Vec::new(),
                folders: Vec::new(),
                pins_collapsed: false,
                profile: None,
            }]
        };
        let panic_loader = || -> Vec<crate::prefs::SavedSpace> {
            panic!("load_spaces should not run for empty or Agents targets");
        };

        assert_eq!(
            resolve_switch_space_target("   ", panic_loader)
                .err()
                .expect("empty space should fail")
                .code,
            code::BAD_REQUEST
        );
        assert!(resolve_switch_space_target("Agents", panic_loader)
            .expect("Agents should resolve")
            .is_none());
        assert_eq!(
            resolve_switch_space_target("work", sample)
                .expect("case-insensitive name should match")
                .expect("should resolve to space")
                .id,
            7
        );
        assert_eq!(
            resolve_switch_space_target("7", sample)
                .expect("numeric id should match")
                .expect("should resolve to space")
                .id,
            7
        );
        assert_eq!(
            resolve_switch_space_target("missing", sample)
                .err()
                .expect("unknown space should fail")
                .code,
            code::REFUSED
        );
    }

    fn tab_refs(
        document: &str,
        view: SnapshotCacheKey,
        text: &str,
        refs: &[(&str, u32, &str)],
    ) -> TabRefs {
        let mut nodes = HashMap::new();
        let mut renderer_refs = HashMap::new();
        for &(id, node_id, called) in refs {
            nodes.insert(
                id.to_string(),
                RefEntry {
                    called: called.to_string(),
                    target: RefTarget::Renderer {
                        frame_id: "main".to_string(),
                        node_id,
                        frame_offset: (0.0, 0.0),
                    },
                },
            );
            renderer_refs.insert(("main".to_string(), node_id), id.to_string());
        }
        TabRefs {
            document: document.to_string(),
            nodes,
            node_to_ref: HashMap::new(),
            renderer_refs,
            next_ref: refs.len() + 1,
            last_texts: HashMap::from([(view, text.to_string())]),
            cached_epoch: 0,
            cached_key: None,
            cached_heading: String::new(),
            cached_ref_count: refs.len(),
            cached_folded: 0,
        }
    }

    fn full_view() -> SnapshotCacheKey {
        (true, Scope::Full, None, None, false, false, 65536)
    }

    fn header_view() -> SnapshotCacheKey {
        (
            true,
            Scope::Viewport,
            Some(".vector-header-end".to_string()),
            None,
            false,
            false,
            65536,
        )
    }

    #[test]
    fn scoped_snapshot_keeps_refs_from_earlier_snapshot_of_same_document() {
        let full = tab_refs(
            "doc1",
            full_view(),
            "full text",
            &[
                ("e1", 1, "the link \"Home\""),
                ("e40", 40, "the link \"C\""),
            ],
        );
        let mut scoped = tab_refs(
            "doc1",
            header_view(),
            "header text",
            &[
                ("e1", 1, "the link \"Main page\""),
                ("e3", 3, "the button \"Search\""),
            ],
        );
        scoped.next_ref = 4;
        let merged = merge_tab_refs(Some(full), scoped);

        let mut ids: Vec<&str> = merged.nodes.keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["e1", "e3", "e40"]);
        assert_eq!(merged.nodes["e1"].called, "the link \"Main page\"");
        assert_eq!(
            merged
                .renderer_refs
                .get(&("main".to_string(), 40))
                .map(String::as_str),
            Some("e40")
        );
        assert_eq!(merged.next_ref, 4);
        // The response counts only what this snapshot saw.
        assert_eq!(merged.cached_ref_count, 2);
        // `diff: true` on each view compares with that same view.
        assert_eq!(merged.last_texts[&full_view()], "full text");
        assert_eq!(merged.last_texts[&header_view()], "header text");
    }

    #[test]
    fn next_ref_keeps_the_highest_number_seen() {
        let mut full = tab_refs("doc1", full_view(), "a", &[("e1", 1, "x")]);
        full.next_ref = 41;
        let scoped = tab_refs("doc1", header_view(), "b", &[("e3", 3, "y")]);
        assert_eq!(merge_tab_refs(Some(full), scoped).next_ref, 41);
    }

    #[test]
    fn snapshot_of_new_document_resets_the_ref_table() {
        let old = tab_refs("doc1", full_view(), "old", &[("e40", 40, "the link")]);
        let fresh = tab_refs("doc2", full_view(), "new", &[("e1", 1, "the button")]);
        let merged = merge_tab_refs(Some(old), fresh);
        assert!(!merged.nodes.contains_key("e40"));
        assert!(merged.nodes.contains_key("e1"));
        assert!(!merged.renderer_refs.contains_key(&("main".to_string(), 40)));
        assert_eq!(merged.next_ref, 2);
        assert_eq!(merged.last_texts.len(), 1);
        assert_eq!(merged.last_texts[&full_view()], "new");
    }

    #[test]
    fn first_snapshot_is_taken_as_is() {
        let fresh = tab_refs("doc1", full_view(), "t", &[("e1", 1, "x")]);
        let merged = merge_tab_refs(None, fresh);
        assert_eq!(merged.nodes.len(), 1);
    }

    #[test]
    fn remembered_view_texts_stay_bounded() {
        let mut prev = tab_refs("doc1", full_view(), "t", &[]);
        for i in 0..MAX_SNAPSHOT_VIEWS {
            prev.last_texts.insert(
                (
                    true,
                    Scope::Subtree,
                    Some(format!("#s{i}")),
                    None,
                    false,
                    false,
                    64 * 1024,
                ),
                String::new(),
            );
        }
        let fresh = tab_refs("doc1", header_view(), "h", &[]);
        let merged = merge_tab_refs(Some(prev), fresh);
        assert!(merged.last_texts.len() <= MAX_SNAPSHOT_VIEWS);
        assert_eq!(merged.last_texts[&header_view()], "h");
    }

    #[test]
    fn open_read_is_clipped_and_lists_what_to_act_on() {
        assert_eq!(clip_read("abc", 5), "abc");
        let clipped = clip_read("abcdefgh", 3);
        assert!(
            clipped.starts_with("abc\n… (5 more characters."),
            "{clipped}"
        );
        let snap = "Title\nhttps://x\n\n- button \"Reject all\" [ref=e2]\n- link \"Next\" [url=/p2, ref=e3]\n";
        assert_eq!(
            actionable_tail(snap),
            "\n\nTo click or type in (in a `script`: p.click(\"e1\")):\n- button \"Reject all\" [ref=e2]\n- link \"Next\" [url=/p2, ref=e3]"
        );
        assert_eq!(
            actionable_tail("Title\n(Nothing on this page can be clicked)"),
            ""
        );
        let many: String = (0..400)
            .map(|i| format!("- link \"Page {i}\" [ref=e{i}]\n"))
            .collect();
        assert_eq!(
            actionable_tail(&many),
            "\n\n(400 things to click or type in: take a `snapshot` to see them.)"
        );
    }

    #[test]
    fn same_address_ignores_only_a_trailing_slash() {
        assert!(same_address("https://example.com/", "https://example.com"));
        assert!(same_address(
            "http://127.0.0.1:9/t/shop",
            "http://127.0.0.1:9/t/shop"
        ));
        assert!(!same_address(
            "http://127.0.0.1:9/t/shop?page=2",
            "http://127.0.0.1:9/t/shop"
        ));
        assert!(!same_address(
            "https://example.com/a",
            "https://example.com/b"
        ));
    }

    #[test]
    fn click_reply_reports_navigation_and_skips_nudge_with_snapshot() {
        assert_eq!(
            click_reply("the button \"Go\"", None, false),
            "Clicked the button \"Go\". Take a new snapshot to see what changed."
        );
        assert_eq!(
            click_reply("the button \"Go\"", Some("https://a.test/post"), false),
            "Clicked the button \"Go\". The page went to https://a.test/post. Take a new snapshot."
        );
        assert_eq!(
            click_reply("the button \"Go\"", Some("https://a.test/post"), true),
            "Clicked the button \"Go\". The page went to https://a.test/post."
        );
        assert_eq!(
            click_reply("the button \"Go\"", None, true),
            "Clicked the button \"Go\"."
        );
        assert!(wants_snapshot(&json!({ "then_snapshot": true })));
        assert!(!wants_snapshot(&json!({ "then_snapshot": "yes" })));
        assert!(!wants_snapshot(&json!({})));
    }

    #[test]
    fn parse_open_space_arg_accepts_string_or_u64() {
        assert_eq!(parse_open_space_arg(&json!({})).unwrap(), None);
        assert_eq!(
            parse_open_space_arg(&json!({ "space": null })).unwrap(),
            None
        );
        assert_eq!(
            parse_open_space_arg(&json!({ "space": "  Work  " })).unwrap(),
            Some("Work".to_string())
        );
        assert_eq!(
            parse_open_space_arg(&json!({ "space": 42 })).unwrap(),
            Some("42".to_string())
        );
        assert_eq!(
            parse_open_space_arg(&json!({ "space": "   " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_open_space_arg(&json!({ "space": -1 }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_open_space_arg(&json!({ "space": true }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn validate_open_space_combination_rejects_conflicting_args() {
        assert!(validate_open_space_combination(None, Some("t1"), Some("ephemeral"), true).is_ok());
        assert!(
            validate_open_space_combination(Some("Agents"), None, Some("ephemeral"), true).is_ok()
        );
        assert!(validate_open_space_combination(Some("Work"), None, None, false).is_ok());

        let err =
            validate_open_space_combination(Some("Work"), Some("t1"), None, false).unwrap_err();
        assert_eq!(err.code, code::BAD_REQUEST);

        let err = validate_open_space_combination(Some("Work"), None, Some("ephemeral"), false)
            .unwrap_err();
        assert_eq!(err.code, code::BAD_REQUEST);

        let err = validate_open_space_combination(Some("Work"), None, None, true).unwrap_err();
        assert_eq!(err.code, code::BAD_REQUEST);
    }

    #[test]
    fn format_release_text_distinguishes_claimed_and_task_spaces() {
        assert_eq!(format_release_text(false, true, &[]), "Done. Space closed.");
        assert_eq!(
            format_release_text(false, false, &[]),
            "Done. Space handed to the person."
        );
        assert_eq!(
            format_release_text(false, false, &[3, 5]),
            "Done. Space handed to the person (kept t3, t5)."
        );
        assert_eq!(
            format_release_text(true, false, &[]),
            "Done. Detached from space."
        );
        assert_eq!(
            format_release_text(true, false, &[7]),
            "Done. Detached from space (kept t7)."
        );
    }

    #[test]
    fn parse_input_mode_accepts_known_values_and_rejects_others() {
        assert_eq!(parse_input_mode(&json!({})).unwrap(), InputMode::Auto);
        assert_eq!(
            parse_input_mode(&json!({ "mode": null })).unwrap(),
            InputMode::Auto
        );
        assert_eq!(
            parse_input_mode(&json!({ "mode": "auto" })).unwrap(),
            InputMode::Auto
        );
        assert_eq!(
            parse_input_mode(&json!({ "mode": "trusted" })).unwrap(),
            InputMode::Trusted
        );
        assert_eq!(
            parse_input_mode(&json!({ "mode": "fast" })).unwrap(),
            InputMode::Fast
        );
        assert_eq!(
            parse_input_mode(&json!({ "mode": "bogus" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_input_mode(&json!({ "mode": 42 })).unwrap_err().code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn partition_batch_steps_coalesces_tx_and_preserves_trusted_clicks() {
        let open = Guardrails::default();
        let steps = vec![
            (
                "type".to_string(),
                json!({ "ref": "e1", "text": "Alice", "clear": true }),
            ),
            (
                "select".to_string(),
                json!({ "locator": "css:#role", "values": ["admin"] }),
            ),
            ("scroll".to_string(), json!({ "ref": "e2" })),
            ("click".to_string(), json!({ "ref": "e3" })),
            (
                "click".to_string(),
                json!({ "locator": "css:#fast", "mode": "fast" }),
            ),
            (
                "type".to_string(),
                json!({ "locator": "css:#note", "text": "hi" }),
            ),
        ];
        let chunks = partition_batch_steps(
            &steps,
            Some(1),
            InputMode::Auto,
            false,
            &open,
            |_tab, _r| Some(String::new()),
        );
        assert_eq!(
            chunks,
            vec![
                BatchChunk::Tx {
                    step_indices: vec![0, 1, 2],
                    tab: 1,
                    frame_id: String::new(),
                    fuse_snapshot: false,
                },
                BatchChunk::Sequential(3),
                BatchChunk::Tx {
                    step_indices: vec![4, 5],
                    tab: 1,
                    frame_id: String::new(),
                    fuse_snapshot: false,
                },
            ]
        );
    }

    #[test]
    fn partition_batch_steps_splits_tabs_and_cdp_refs() {
        let open = Guardrails::default();
        let steps = vec![
            (
                "type".to_string(),
                json!({ "tab": "t1", "ref": "e1", "text": "a" }),
            ),
            (
                "type".to_string(),
                json!({ "tab": "t1", "ref": "e2", "text": "b" }),
            ),
            (
                "type".to_string(),
                json!({ "tab": "t2", "ref": "e3", "text": "c" }),
            ),
            (
                "type".to_string(),
                json!({ "tab": "t2", "ref": "cdp1", "text": "d" }),
            ),
            (
                "type".to_string(),
                json!({ "tab": "t2", "ref": "e4", "text": "e" }),
            ),
        ];
        let chunks =
            partition_batch_steps(&steps, Some(1), InputMode::Auto, false, &open, |_, r| {
                if r == "cdp1" {
                    None
                } else {
                    Some("main".to_string())
                }
            });
        assert_eq!(
            chunks,
            vec![
                BatchChunk::Tx {
                    step_indices: vec![0, 1],
                    tab: 1,
                    frame_id: "main".to_string(),
                    fuse_snapshot: false,
                },
                BatchChunk::Sequential(2),
                BatchChunk::Sequential(3),
                BatchChunk::Sequential(4),
            ]
        );
    }

    #[test]
    fn partition_batch_steps_fuses_then_snapshot_only_on_final_main_chunk() {
        let open = Guardrails::default();
        let single_main = vec![(
            "type".to_string(),
            json!({ "locator": "css:#name", "text": "Ada" }),
        )];
        assert_eq!(
            partition_batch_steps(
                &single_main,
                Some(1),
                InputMode::Auto,
                true,
                &open,
                |_, _| Some("main".to_string()),
            ),
            vec![BatchChunk::Tx {
                step_indices: vec![0],
                tab: 1,
                frame_id: String::new(),
                fuse_snapshot: true,
            }]
        );

        let single_subframe = vec![("type".to_string(), json!({ "ref": "e1", "text": "Ada" }))];
        assert_eq!(
            partition_batch_steps(
                &single_subframe,
                Some(1),
                InputMode::Auto,
                true,
                &open,
                |_, _| Some("subframe-1".to_string()),
            ),
            vec![BatchChunk::Sequential(0)]
        );
    }

    #[test]
    fn partition_batch_steps_respects_read_only_guardrails() {
        let read_only = guarded(None, true);
        let steps = vec![
            (
                "type".to_string(),
                json!({ "locator": "css:#name", "text": "Ada" }),
            ),
            (
                "select".to_string(),
                json!({ "locator": "css:#role", "values": ["user"] }),
            ),
            (
                "click".to_string(),
                json!({ "locator": "css:#fast", "mode": "fast" }),
            ),
        ];
        assert_eq!(
            partition_batch_steps(
                &steps,
                Some(1),
                InputMode::Fast,
                true,
                &read_only,
                |_, _| Some("main".to_string()),
            ),
            vec![
                BatchChunk::Sequential(0),
                BatchChunk::Sequential(1),
                BatchChunk::Sequential(2),
            ]
        );
    }

    #[test]
    fn parse_network_apis_parses_filter_and_clamps_limit() {
        assert_eq!(
            parse_network_params(&json!({ "action": "apis" })).unwrap(),
            NetworkAction::Apis {
                filter: None,
                limit: 50,
            }
        );
        assert_eq!(
            parse_network_params(&json!({
                "action": "apis",
                "filter": "  /api/items  ",
                "limit": 999,
            }))
            .unwrap(),
            NetworkAction::Apis {
                filter: Some("/api/items".into()),
                limit: 200,
            }
        );
        assert_eq!(
            parse_network_params(&json!({
                "action": "apis",
                "filter": "   ",
                "limit": 0,
            }))
            .unwrap(),
            NetworkAction::Apis {
                filter: None,
                limit: 1,
            }
        );

        let reply = format_api_endpoints_reply(vec![json!({
            "method": "GET",
            "origin": "http://127.0.0.1:8000",
            "template": "/api/items",
            "count": 2,
            "pagination_params": ["page", "limit"],
            "auth_headers": ["x-csrf-token"],
            "graphql_op": "ListItems",
        })]);
        let text = reply["text"].as_str().unwrap();
        assert!(text.contains("GET http://127.0.0.1:8000/api/items (2x;"));
        assert!(text.contains("op=ListItems"));
        assert!(text.contains("pagination=[page,limit]"));
        assert!(text.contains("auth=[x-csrf-token]"));
        assert_eq!(reply["apis"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn parse_fetch_requests_validates_and_enforces_allowed_domains() {
        assert_eq!(
            parse_fetch_params(&json!({ "requests": [] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_fetch_params(&json!({ "requests": [{ "method": "GET" }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );

        match parse_fetch_params(&json!({
            "requests": [
                { "url": "/api/items?page=1" },
                { "url": "https://api.example.com/v2", "method": "POST", "headers": { "x-a": "1" }, "body": "{}" }
            ],
            "concurrency": 99
        }))
        .unwrap()
        {
            FetchParams::Batch {
                requests,
                concurrency,
            } => {
                assert_eq!(requests.len(), 2);
                assert_eq!(requests[0].url, "/api/items?page=1");
                assert_eq!(requests[0].method, "GET");
                assert_eq!(requests[1].method, "POST");
                assert_eq!(requests[1].body.as_deref(), Some("{}"));
                assert_eq!(concurrency, 16);
            }
            other => panic!("expected Batch, got {other:?}"),
        }

        let scoped = guarded(Some(&["example.com"]), false);
        assert!(check_guardrails(
            &scoped,
            "fetch",
            &json!({
                "requests": [
                    { "url": "/api/items?page=1" },
                    { "url": "https://api.example.com/v2" }
                ]
            })
        )
        .is_ok());
        let refused = check_guardrails(
            &scoped,
            "fetch",
            &json!({
                "requests": [
                    { "url": "https://api.example.com/v2" },
                    { "url": "https://evil.net/steal" }
                ]
            }),
        )
        .unwrap_err();
        assert_eq!(refused.code, code::REFUSED);
        assert!(refused.message.contains("evil.net"));
    }

    #[test]
    fn parse_wait_watch_validates_conditions() {
        let w = parse_wait_params(&json!({
            "for": "watch",
            "conditions": [
                { "kind": "network", "value": "page=2" },
                { "kind": "selector", "value": "#ready", "state": "visible" },
                { "kind": "attribute", "value": "#btn", "attribute": "disabled", "expected": "false" }
            ],
            "timeout_ms": 2500
        }))
        .unwrap();
        let conditions = w.conditions.unwrap();
        assert_eq!(conditions.len(), 3);
        assert_eq!(conditions[0].kind, "network");
        assert_eq!(conditions[0].value, "page=2");
        assert_eq!(conditions[1].state.as_deref(), Some("visible"));
        assert_eq!(conditions[2].attribute.as_deref(), Some("disabled"));
        assert_eq!(conditions[2].expected.as_deref(), Some("false"));
        assert_eq!(w.timeout, Duration::from_millis(2500));

        for bad in [
            json!({ "for": "watch" }),
            json!({ "for": "watch", "conditions": [] }),
            json!({ "for": "watch", "conditions": [{ "kind": "bogus", "value": "x" }] }),
            json!({ "for": "watch", "conditions": [{ "kind": "network", "value": "  " }] }),
            json!({ "for": "watch", "conditions": [{ "kind": "selector", "value": "#a", "state": "bogus" }] }),
            json!({ "for": "watch", "conditions": [{ "kind": "attribute", "value": "#a" }] }),
        ] {
            assert_eq!(
                parse_wait_params(&bad).unwrap_err().code,
                code::BAD_REQUEST,
                "expected BAD_REQUEST for {bad}"
            );
        }
    }

    #[test]
    fn fast_active_tab_update_guards_explicit_non_active_tab() {
        // Unnamed calls always update fast_router.active_tab.
        assert_eq!(fast_active_tab_update(None, 5, Some(5)), Some(5));
        assert_eq!(fast_active_tab_update(None, 5, None), Some(5));

        // Explicit `tab` matching the space's active tab (e.g. open -> arrive) updates.
        assert_eq!(fast_active_tab_update(Some(7), 7, Some(7)), Some(7));

        // Explicit `tab` targeting a background/non-active tab must NOT overwrite active_tab.
        assert_eq!(fast_active_tab_update(Some(9), 9, Some(7)), None);
        assert_eq!(fast_active_tab_update(Some(9), 9, None), None);
    }

    #[test]
    fn eval_trouble_maps_cancellation_to_refused() {
        let active_cancel = AtomicBool::new(true);
        let err = eval_trouble(Trouble::Failed("timeout".into()), &active_cancel);
        assert_eq!(err.code, code::REFUSED);
        assert_eq!(err.message, "Cancelled.");

        let not_cancelled = AtomicBool::new(false);
        let msg_cancelled = eval_trouble(Trouble::Failed("Cancelled.".into()), &not_cancelled);
        assert_eq!(msg_cancelled.code, code::REFUSED);

        let ordinary = eval_trouble(Trouble::Failed("ReferenceError".into()), &not_cancelled);
        assert_eq!(ordinary.code, code::FAILED);
    }

    #[test]
    fn fused_batch_snapshot_falls_back_when_iframes_present() {
        assert!(should_use_fused_batch_snapshot(true, 0));
        assert!(!should_use_fused_batch_snapshot(true, 1));
        assert!(!should_use_fused_batch_snapshot(false, 0));
    }

    #[test]
    fn default_download_dir_override_always_ends_with_separator() {
        let dir = default_download_dir_override();
        assert!(
            dir.to_string_lossy().ends_with(std::path::MAIN_SEPARATOR),
            "fallback download override must be treated as a directory: {}",
            dir.display()
        );
    }
}
