//! Tabs that have gone unused. A background tab sleeps: its page is unloaded
//! and its row stays, with its title, icon and address, ready to load again.
//! A Today tab left long enough moves to the archive, where the command bar
//! can find it.
//!
//! A tab whose site may show notifications never sleeps: they only come from
//! a page that is open (there is no push here), so a sleeping Gmail or Slack
//! would go quiet and its unread count would stop where it was.
//!
//! Sleeping loses what a page holds in memory, so a page is asked first. Sound
//! it plays, text typed into its forms, a focused rich-text editor
//! (`contenteditable`, `designMode`) and an `onbeforeunload` handler keep it
//! awake, in its own document and in every same-origin frame inside it. Sound
//! from frames of other sites counts too, through what `audio.js` reports for
//! each frame; Web Audio and `addEventListener("beforeunload")` cannot be
//! seen from here. No answer by the next look counts as nothing to lose.
//!
//! Memory pressure asks the same way at `Warning`. Only `Critical` unloads
//! without asking, as the system is about to start killing processes.
//!
//! Unloading costs the person every time it was not needed: a reload, and
//! whatever the page held. Keeping a page loaded costs nothing while memory
//! is plentiful. So outside memory pressure a page is only unloaded once it
//! has gone unused for `tab_sleep_minutes`; how many are loaded does not
//! matter until macOS says memory is short (`on_memory_pressure`). Until then
//! background tabs are only frozen, which keeps the page as it was.
//!
//! An agent's Space goes cold once nobody is in it: no window shows it, none
//! of its tabs has been looked at for `space_sleep_minutes`, and its agent
//! has disconnected or gone quiet for `AGENT_QUIET` (a Space the person has
//! taken over is in use). Then every loaded tab of it is put to sleep the
//! same careful way, without waiting out each tab's own timer. The person's
//! own Spaces never go cold as a whole: their background tabs freeze, and
//! sleep on the per-tab timer like any other. A page an agent call is acting
//! on, or whose DevTools session holds what a reload would lose
//! (interception or blocking rules, a file chooser or dialog waiting), stays
//! awake.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::{App, Context, Entity, Task};
use gpui_cef::Webview;

use super::{BrowserWindow, Tab};
use crate::{notifications::Permission, page_channel::origin_of, session::unix_now};

/// How often a window looks over its tabs.
const TICK: Duration = Duration::from_secs(30);
/// How long a background tab in the active Space waits before freezing.
const TAB_FREEZE_DELAY: Duration = Duration::from_secs(120);
/// How long a background tab in another Space waits before freezing.
const SPACE_FREEZE_DELAY: Duration = Duration::from_secs(120);
/// How many Today tabs stay loaded under `Warning` memory pressure; the least
/// recently used beyond it are asked to sleep. Pinned tabs and favorites are the
/// apps people keep open for their messages, so they are left out.
const WARN_PRESSURE_CAP: usize = 3;
/// How long a tab asked under `Warning` gets to answer before its silence
/// counts as unknown and enters backoff. The ask goes out when macOS says memory
/// is short, which can be just before a look, so the look alone is no deadline.
const PRESSURE_ANSWER_WINDOW: Duration = Duration::from_secs(10);
/// How long an agent still connected must go without a call before its
/// Space may go cold: long enough for it to think between steps.
const AGENT_QUIET: Duration = Duration::from_secs(5 * 60);
/// How long to wait before freezing or probing a tab again after it answered
/// that it has unsaved work or active media.
const BUSY_BACKOFF: Duration = Duration::from_secs(300);
/// What a page's answer starts with, among its messages.
const ANSWER_PREFIX: &str = "orbit-idle:";
/// Whether the page has something to lose, as a JavaScript expression. Looks
/// through every frame it can reach: a cross-origin one throws on `document`.
const HAS_WORK_IN_IT: &str = r#"(() => {
  const playing = m => !m.paused && !m.ended && !m.muted && m.volume > 0;
  const typed = f => f.type !== 'hidden'
    && ((f.type === 'checkbox' || f.type === 'radio')
      ? f.checked !== f.defaultChecked
      : f.value !== f.defaultValue);
  const editing = d => {
    if (d.designMode === 'on') return true;
    let el = d.activeElement;
    while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
    return Boolean(el && el.isContentEditable);
  };
  const selectChanged = s => {
    if (s.disabled) return false;
    const opts = [...s.options];
    if (s.multiple) return opts.some(o => o.selected !== o.defaultSelected);
    let def = -1;
    for (let i = opts.length - 1; i >= 0; i--) {
      if (opts[i].defaultSelected) { def = i; break; }
    }
    if (def === -1) {
      def = opts.findIndex(o => !o.disabled
        && !(o.parentElement && o.parentElement.tagName === 'OPTGROUP' && o.parentElement.disabled));
    }
    return s.selectedIndex !== def;
  };
  const rootBusy = (root, shadowDepth) => {
    if ([...root.querySelectorAll('audio, video')].some(playing)
      || Boolean(root.pictureInPictureElement)
      || [...root.querySelectorAll('textarea, input')].some(typed)
      || [...root.querySelectorAll('select')].some(selectChanged)) return true;
    if (shadowDepth >= 8) return false;
    for (const el of root.querySelectorAll('*')) {
      if (el.shadowRoot && rootBusy(el.shadowRoot, shadowDepth + 1)) return true;
    }
    return false;
  };
  const busy = (w, depth) => {
    let d;
    try { d = w.document; } catch (_) { return false; }
    if (!d) return false;
    if (rootBusy(d, 0)
      || editing(d)
      || typeof w.onbeforeunload === 'function') return true;
    if (depth >= 5) return false;
    for (let i = 0; i < w.frames.length; i++) {
      if (busy(w.frames[i], depth + 1)) return true;
    }
    return false;
  };
  return busy(window, 0);
})()"#;

/// At most one pre-warmed `about:blank` OSR webview held on behalf of an active
/// agent session so sequential `agent_open(..., new_tab: true)` calls skip cold
/// CEF browser creation. Dropped immediately on memory pressure or when the
/// window has zero active agent Spaces.
pub(super) struct SpareAgentTab {
    pub(super) profile: String,
    pub(super) webview: Entity<Webview>,
    #[allow(dead_code)]
    pub(super) created_at: Instant,
}

#[derive(Default)]
pub(super) struct IdleTabs {
    /// Tabs asked at the last look, and not answered yet.
    asked: HashSet<u64>,
    /// Of those, the ones asked because memory is short (`Warning`), not
    /// because of time, and when: an answer of nothing to lose puts them to
    /// sleep however recently they were used.
    pressure_asked: HashMap<u64, Instant>,
    /// Tabs that answered `"true"` (active work/media), mapped to the Unix
    /// timestamp until which idle freezing and probing backs off.
    busy_until: HashMap<u64, u64>,
    /// Tabs put to sleep since an agent last reached their page, so the next
    /// agent call that does is told, once, that the page was reloaded.
    slept: HashSet<u64>,
    /// Pre-warmed spare OSR webview for active agent sessions (0 when idle).
    pub(super) spare_agent_tab: Option<SpareAgentTab>,
    /// Debounced timer task that allocates a replacement `spare_agent_tab`.
    pub(super) spare_warm_task: Option<Task<()>>,
}

impl IdleTabs {
    fn is_busy(&self, id: u64, now: u64) -> bool {
        is_busy(&self.busy_until, id, now)
    }

    fn mark_busy(&mut self, id: u64, now: u64) {
        self.busy_until
            .insert(id, now.saturating_add(BUSY_BACKOFF.as_secs()));
    }

    pub(super) fn clear_pending_probe(&mut self, id: u64) {
        self.asked.remove(&id);
        self.pressure_asked.remove(&id);
    }

    fn prune(&mut self, existing: &HashSet<u64>, now: u64) {
        self.slept.retain(|id| existing.contains(id));
        self.busy_until
            .retain(|id, until| existing.contains(id) && now < *until);
    }
}

fn is_busy(busy_until: &HashMap<u64, u64>, id: u64, now: u64) -> bool {
    busy_until.get(&id).is_some_and(|&until| now < until)
}

/// An agent in a Space, as far as the Space going cold goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum AgentUse {
    /// Connected and free to act: `quiet_for` since a call of its last
    /// started or ended, and `calling` while one is under way.
    Working { quiet_for: Duration, calling: bool },
    /// The person has taken the Space over and is using it.
    TakenOver,
    /// It has disconnected, leaving the Space behind.
    Finished,
}

/// Whether an agent leaves its Space free to go cold. No agent does.
fn agent_lets_go(agent: Option<AgentUse>) -> bool {
    match agent {
        None | Some(AgentUse::Finished) => true,
        Some(AgentUse::TakenOver) => false,
        Some(AgentUse::Working { quiet_for, calling }) => !calling && quiet_for >= AGENT_QUIET,
    }
}

/// A Space, as far as going cold goes.
#[derive(Debug, Clone, Copy)]
struct SpaceUse {
    /// A window shows it.
    shown: bool,
    /// When its most recently used tab was last showing. `None` with no tabs.
    last_used: Option<u64>,
    agent: Option<AgentUse>,
}

/// Whether nobody is in a Space any more, so all of it may sleep. `limit` is
/// `space_sleep_minutes`; `None` turns this off. Idle duration is measured from
/// the later of user last-left and agent last-call-finished (`quiet_for`).
fn is_cold(space: &SpaceUse, limit: Option<Duration>, now: u64) -> bool {
    let Some(limit) = limit else {
        return false;
    };
    if space.shown {
        return false;
    }
    let agent_quiet_long_enough = match space.agent {
        None | Some(AgentUse::Finished) => true,
        Some(AgentUse::TakenOver) => false,
        Some(AgentUse::Working { quiet_for, calling }) => !calling && quiet_for >= limit,
    };
    agent_quiet_long_enough
        && space
            .last_used
            .is_none_or(|last| now.saturating_sub(last) >= limit.as_secs())
}

/// The tabs of a cold Space that may be unloaded: every loaded one, pinned or
/// not, that does not have to stay awake.
fn to_sleep_cold(tabs: &[TabUse]) -> Vec<u64> {
    tabs.iter()
        .filter(|tab| tab.loaded && !tab.stays_awake())
        .map(|tab| tab.id)
        .collect()
}

/// A tab, as far as going idle goes.
#[derive(Debug, Clone, Copy)]
struct TabUse {
    id: u64,
    pinned: bool,
    /// On screen or being moved: it is in use whatever the time says.
    in_use: bool,
    loaded: bool,
    in_call: bool,
    /// Its site may show notifications, which only an open page can.
    notifies: bool,
    crashed: bool,
    /// An agent call is acting on it, or its DevTools session holds what a
    /// reload would lose (`crate::agent::page::Page::has_live_state`).
    held: bool,
    frozen: bool,
    playing_audio: bool,
    in_active_space: bool,
    last_used: u64,
    inactive_elapsed: Duration,
}

impl TabUse {
    /// Whatever the time says, this page has to stay loaded.
    fn stays_awake(&self) -> bool {
        self.in_use
            || self.in_call
            || self.notifies
            || self.crashed
            || self.held
            || self.playing_audio
    }
}

impl TabUse {
    fn unused_for(&self, limit: Duration, now: u64) -> bool {
        now.saturating_sub(self.last_used) >= limit.as_secs()
    }

    fn inactive_for(&self, limit: Duration) -> bool {
        self.inactive_elapsed >= limit
    }
}

/// The Today tabs due for the archive. A loaded one is asked first, like one
/// going to sleep, and each look asks again, as it may be done by now.
fn to_archive(tabs: &[TabUse], limit: Duration, now: u64) -> Vec<u64> {
    tabs.iter()
        .filter(|tab| {
            !tab.pinned
                && !tab.in_use
                && !tab.in_call
                && !tab.notifies
                && !tab.held
                && !tab.playing_audio
        })
        .filter(|tab| tab.unused_for(limit, now))
        .map(|tab| tab.id)
        .collect()
}

/// The loaded tabs that could be unloaded. A crashed tab is left, so its row
/// keeps saying what happened to it.
fn to_sleep(tabs: &[TabUse], limit: Duration) -> Vec<u64> {
    tabs.iter()
        .filter(|tab| tab.loaded && !tab.stays_awake())
        .filter(|tab| tab.inactive_for(limit))
        .map(|tab| tab.id)
        .collect()
}

/// Whether a tab can be frozen without losing user-visible playback or state.
fn can_freeze(tab: &TabUse) -> bool {
    tab.loaded && !tab.frozen && !tab.stays_awake()
}

/// The loaded background tabs that are ready to freeze. Tabs in the active
/// Space use `tab_limit`, while tabs in other Spaces use `space_limit`.
fn to_freeze(tabs: &[TabUse], tab_limit: Duration, space_limit: Duration) -> Vec<u64> {
    tabs.iter()
        .filter(|tab| can_freeze(tab))
        .filter(|tab| {
            let limit = if tab.in_active_space {
                tab_limit
            } else {
                space_limit
            };
            tab.inactive_for(limit)
        })
        .map(|tab| tab.id)
        .collect()
}

/// Like [`to_freeze`], skipping tabs with an in-flight idle probe (`asked`) or
/// still inside their post-`"true"` backoff window (`busy_until`).
fn to_freeze_eligible(
    tabs: &[TabUse],
    tab_limit: Duration,
    space_limit: Duration,
    now: u64,
    asked: &HashSet<u64>,
    busy_until: &HashMap<u64, u64>,
) -> Vec<u64> {
    to_freeze(tabs, tab_limit, space_limit)
        .into_iter()
        .filter(|id| !asked.contains(id) && !is_busy(busy_until, *id, now))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdleAnswerAction {
    Archive,
    Sleep,
    Keep,
}

/// Decides what to do when a tab answers `"false"` (nothing to lose) to an
/// idle probe, re-checking current eligibility so a tab asked only for archive
/// that became pinned/held is not accidentally slept. `sleep_ids` may sleep
/// whatever their timer says: the tabs of a cold Space, and a tab asked
/// because memory is short.
fn decide_idle_answer(
    id: u64,
    user_tabs: &[TabUse],
    sleep_ids: &[u64],
    archive_limit: Option<Duration>,
    sleep_limit: Option<Duration>,
    now: u64,
) -> IdleAnswerAction {
    if archive_limit.is_some_and(|limit| to_archive(user_tabs, limit, now).contains(&id)) {
        return IdleAnswerAction::Archive;
    }
    let eligible_to_sleep = sleep_limit
        .is_some_and(|limit| to_sleep(user_tabs, limit).contains(&id))
        || sleep_ids.contains(&id);
    if eligible_to_sleep {
        IdleAnswerAction::Sleep
    } else {
        IdleAnswerAction::Keep
    }
}

/// The loaded Today tabs past `cap` most recently used, which sleep early
/// under memory pressure.
/// Tabs in use count among the most recent, as they are. Pinned tabs and
/// favorites neither count nor sleep early, and nor do tabs that show
/// notifications, which never sleep.
fn over_the_cap_with_limit(tabs: &[TabUse], cap: usize) -> Vec<u64> {
    let mut loaded: Vec<&TabUse> = tabs
        .iter()
        .filter(|tab| tab.loaded && !tab.pinned && !tab.notifies)
        .collect();
    loaded.sort_by_key(|tab| (!tab.in_use, std::cmp::Reverse(tab.last_used)));
    loaded
        .into_iter()
        .skip(cap)
        .filter(|tab| !tab.stays_awake())
        .map(|tab| tab.id)
        .collect()
}

impl BrowserWindow {
    /// Starts looking over this window's tabs, for as long as it is open.
    pub(super) fn watch_idle_tabs(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            if this.update(cx, |this, cx| this.tend_idle_tabs(cx)).is_err() {
                break;
            }
        })
        .detach();
    }

    /// The tabs of the person's own Spaces (and borrowed user Spaces), for the
    /// per-tab timer, the pressure cap and the archive. Agent TaskSpaces only
    /// sleep as a whole, once cold.
    fn tab_uses(&self, cx: &Context<Self>) -> Vec<TabUse> {
        let window_id = self.browser_window_id(cx);
        self.spaces
            .iter()
            .enumerate()
            .filter(|(_, space)| !space.is_task_space())
            .flat_map(|(index, space)| {
                let in_active_space = index == self.current;
                space
                    .favorites
                    .iter()
                    .chain(&space.tabs)
                    .map(move |tab| self.tab_use(tab, in_active_space, window_id, cx))
            })
            .collect()
    }

    fn browser_window_id(&self, _cx: &Context<Self>) -> Option<gpui::WindowId> {
        self.window_id
    }

    fn tab_use(
        &self,
        tab: &Tab,
        in_active_space: bool,
        window_id: Option<gpui::WindowId>,
        cx: &App,
    ) -> TabUse {
        TabUse {
            id: tab.id,
            pinned: tab.pinned,
            // A floating video is being watched, wherever its page is.
            in_use: self.shows_tab(tab.id)
                || self.dragging_tab == Some(tab.id)
                || self.floated.contains(&tab.id),
            loaded: tab.webview.is_some(),
            in_call: tab
                .webview
                .as_ref()
                .is_some_and(|webview| webview.read(cx).media_access().any()),
            notifies: tab.webview.as_ref().is_some_and(|webview| {
                origin_of(&webview.read(cx).url()).is_some_and(|origin| {
                    let answer = self.notifications_answer(&origin);
                    Permission::of(Some(&origin), answer) == Permission::Granted
                })
            }),
            crashed: tab.crashed.is_some(),
            held: Self::agent_holds(tab, cx) || self.extension_holds(tab, window_id, cx),
            frozen: tab
                .webview
                .as_ref()
                .is_some_and(|webview| webview.read(cx).is_frozen()),
            playing_audio: self.page_ui.audio.is_audible(tab.id),
            in_active_space,
            last_used: tab.last_used,
            inactive_elapsed: tab
                .inactive_since
                .filter(|_| !self.shows_tab(tab.id))
                .map_or(Duration::ZERO, |since| since.elapsed()),
        }
    }

    /// Whether an agent call is acting on the tab's page, or its DevTools
    /// session holds state a reload would lose.
    fn agent_holds(tab: &Tab, cx: &App) -> bool {
        crate::agent::tools::tab_is_locked(tab.id)
            || tab.webview.as_ref().is_some_and(|webview| {
                webview
                    .read(cx)
                    .target_id()
                    .is_some_and(|target| crate::agent::page::Page::has_live_state(&target))
            })
    }

    /// Whether an open extension side panel or active extension access holds
    /// this tab so idle freezing/sleeping skips it.
    fn extension_holds(&self, tab: &Tab, window_id: Option<gpui::WindowId>, cx: &App) -> bool {
        let Some(window_id) = window_id else {
            return false;
        };
        let Some(hub) = self.space_hub(cx) else {
            return false;
        };
        let target = tab.webview.as_ref().and_then(|w| w.read(cx).target_id());
        hub.read(cx).holds_target(window_id, target.as_deref())
    }

    fn space_use(&self, index: usize, cx: &App) -> SpaceUse {
        let space = &self.spaces[index];
        SpaceUse {
            shown: index == self.current,
            last_used: space
                .favorites
                .iter()
                .chain(&space.tabs)
                .map(|tab| tab.last_used)
                .max(),
            agent: space.control.as_ref().map(|control| {
                control.idle_use(crate::agent::has_call_in_flight(control.connection, cx))
            }),
        }
    }

    /// The loaded tabs of every cold agent TaskSpace that may sleep now.
    fn cold_space_tabs(&self, limit: Option<Duration>, now: u64, cx: &Context<Self>) -> Vec<u64> {
        let window_id = self.browser_window_id(cx);
        (0..self.spaces.len())
            .filter(|&index| self.spaces[index].is_task_space())
            .filter(|&index| is_cold(&self.space_use(index, cx), limit, now))
            .flat_map(|index| {
                let space = &self.spaces[index];
                let in_active_space = index == self.current;
                let tabs: Vec<TabUse> = space
                    .favorites
                    .iter()
                    .chain(&space.tabs)
                    .map(|tab| self.tab_use(tab, in_active_space, window_id, cx))
                    .collect();
                to_sleep_cold(&tabs)
            })
            .filter(|id| !self.idle.is_busy(*id, now))
            .collect()
    }

    /// Tabs of agent TaskSpaces whose agent is idle or finished,
    /// eligible for eviction under `Level::Warning` memory pressure.
    fn idle_agent_space_tabs(&self, cx: &Context<Self>) -> Vec<TabUse> {
        let window_id = self.browser_window_id(cx);
        (0..self.spaces.len())
            .filter(|&index| {
                self.spaces[index].is_task_space() && agent_lets_go(self.space_use(index, cx).agent)
            })
            .flat_map(|index| {
                let space = &self.spaces[index];
                let in_active_space = index == self.current;
                space
                    .favorites
                    .iter()
                    .chain(&space.tabs)
                    .map(move |tab| self.tab_use(tab, in_active_space, window_id, cx))
            })
            .collect()
    }

    /// Whether an agent has started on a tab since it was asked whether it
    /// may sleep, or the agent in its Space is at work again: then it stays.
    pub(super) fn agent_needs(&self, id: u64, cx: &App) -> bool {
        let Some(tab) = self.all_tabs().find(|tab| tab.id == id) else {
            return false;
        };
        if Self::agent_holds(tab, cx) {
            return true;
        }
        let space = self
            .find_tab(id)
            .or_else(|| self.find_favorite(id))
            .map(|(space, _)| space);
        space.is_some_and(|index| !agent_lets_go(self.space_use(index, cx).agent))
    }

    /// Whether `tab` was put to sleep since an agent last reached its page.
    /// Asking forgets it, so the agent is told once.
    pub(crate) fn take_slept(&mut self, tab: u64) -> bool {
        self.idle.slept.remove(&tab)
    }

    fn tend_idle_tabs(&mut self, cx: &mut Context<Self>) {
        let now = unix_now();
        let instant_now = Instant::now();
        let showing: Vec<u64> = self
            .all_tabs()
            .map(|tab| tab.id)
            .filter(|id| self.shows_tab(*id))
            .collect();
        for id in showing {
            if let Some(tab) = self.tab_mut(id) {
                tab.last_used = now;
                tab.inactive_since = None;
            }
        }
        let missing_inactive: Vec<u64> = self
            .all_tabs()
            .filter(|tab| {
                tab.webview.is_some() && !self.shows_tab(tab.id) && tab.inactive_since.is_none()
            })
            .map(|tab| tab.id)
            .collect();
        for id in missing_inactive {
            if let Some(tab) = self.tab_mut(id) {
                tab.inactive_since = Some(instant_now);
            }
        }
        let unanswered = std::mem::take(&mut self.idle.asked);
        // Unanswered probes (normal or pressure past `PRESSURE_ANSWER_WINDOW`)
        // are treated as unknown and enter a bounded backoff rather than being
        // blindly discarded. One asked just before this look waits for the
        // next, and its answer is still heard.
        let (due, waiting) = split_pressure_asks(
            std::mem::take(&mut self.idle.pressure_asked),
            &unanswered,
            instant_now,
        );
        for id in waiting.keys() {
            self.idle.asked.insert(*id);
        }
        for id in due {
            self.idle.mark_busy(id, now);
        }
        for id in &unanswered {
            if !waiting.contains_key(id) {
                self.idle.mark_busy(*id, now);
            }
        }
        self.idle.pressure_asked = waiting;
        if let Some(limit) = self.archive_limit() {
            let uses = self.tab_uses(cx);
            let mut archived = Vec::new();
            for id in to_archive(&uses, limit, now) {
                if self.idle.is_busy(id, now) {
                    continue;
                }
                let loaded = uses.iter().any(|tab| tab.id == id && tab.loaded);
                if !loaded {
                    archived.push(id);
                } else {
                    self.ask_if_idle(id, cx);
                }
            }
            self.archive_tabs(archived, now, cx);
        }
        let existing: HashSet<u64> = self.all_tabs().map(|tab| tab.id).collect();
        self.idle.prune(&existing, now);
        let uses = self.tab_uses(cx);
        for id in to_freeze_eligible(
            &uses,
            TAB_FREEZE_DELAY,
            SPACE_FREEZE_DELAY,
            now,
            &self.idle.asked,
            &self.idle.busy_until,
        ) {
            self.freeze_tab(id, cx);
        }
        let settings = crate::settings::current();
        let minutes = |minutes: u64| Duration::from_secs(minutes.saturating_mul(60));
        let mut sleepy = Vec::new();
        if let Some(limit) = settings.tab_sleep_minutes.map(minutes) {
            sleepy = to_sleep(&uses, limit);
        }
        sleepy.extend(self.cold_space_tabs(settings.space_sleep_minutes.map(minutes), now, cx));
        let mut seen = HashSet::new();
        sleepy.retain(|id| seen.insert(*id));
        for id in sleepy {
            if self.idle.asked.contains(&id) || self.idle.is_busy(id, now) {
                continue;
            }
            self.ask_if_idle(id, cx);
        }
    }

    /// How long a Today tab can go unused. A private window keeps its tabs:
    /// the archive is on disk, where nothing of it may go.
    fn archive_limit(&self) -> Option<Duration> {
        let hours = crate::settings::current().today_archive_hours;
        hours
            .filter(|_| !self.is_private())
            .map(|hours| Duration::from_secs(hours.saturating_mul(3600)))
    }

    /// Takes tabs out of Today and puts them in the archive. None of them is
    /// showing, so nothing else in the window moves.
    fn archive_tabs(&mut self, ids: Vec<u64>, now: u64, cx: &mut Context<Self>) {
        let mut archived = Vec::new();
        for id in ids {
            let Some((space, index)) = self.find_tab(id) else {
                continue;
            };
            let tab = self.spaces[space].tabs.remove(index);
            archived.push((tab.url(cx), tab.title(cx)));
            self.teardown_tab_page(&tab, cx);
            if let Some(old) = tab.favicon {
                super::drop_image_deferred(old, cx);
            }
        }
        let count = archived.len();
        crate::archive::add(archived, now);
        if count > 0 {
            let plural = if count == 1 { "" } else { "s" };
            self.show_toast(format!("Archived {count} unused tab{plural}"), cx);
        }
    }

    fn ask_if_idle(&mut self, id: u64, cx: &App) {
        let page = self.all_tabs().find(|tab| tab.id == id);
        if let Some(webview) = page.and_then(|tab| tab.webview.as_ref()) {
            let view = webview.read(cx);
            if view.is_frozen() {
                view.unfreeze();
            }
            let script = format!("{ANSWER_PREFIX:?} + {HAS_WORK_IN_IT}");
            view.eval(&gpui_cef::post_message_script(&script));
            self.idle.asked.insert(id);
        }
    }

    /// A page answering whether it has something to lose. Only heard from a
    /// page that was asked, and all a page can do with its answer is stay
    /// awake or go to sleep itself.
    pub(super) fn on_idle_answer(&mut self, id: u64, message: &str, cx: &mut Context<Self>) {
        let Some(answer) = message.strip_prefix(ANSWER_PREFIX) else {
            return;
        };
        if !self.idle.asked.remove(&id) {
            return;
        }
        let under_pressure = self.idle.pressure_asked.remove(&id).is_some();
        let now = unix_now();
        if answer == "true" {
            self.idle.mark_busy(id, now);
            return;
        }
        let settings = crate::settings::current();
        let minutes = |minutes: u64| Duration::from_secs(minutes.saturating_mul(60));
        let uses = self.tab_uses(cx);
        let mut sleep_ids =
            self.cold_space_tabs(settings.space_sleep_minutes.map(minutes), now, cx);
        if under_pressure {
            sleep_ids.push(id);
        }
        match decide_idle_answer(
            id,
            &uses,
            &sleep_ids,
            self.archive_limit(),
            settings.tab_sleep_minutes.map(minutes),
            now,
        ) {
            IdleAnswerAction::Archive => self.archive_tabs(vec![id], now, cx),
            IdleAnswerAction::Sleep => self.sleep_tab(id, cx),
            IdleAnswerAction::Keep => {}
        }
    }

    /// Unloads a background tab, leaving it as it looked. Showing it again
    /// loads it where it was.
    pub(super) fn sleep_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        self.sleep_tab_internal(id, false, cx);
    }

    fn sleep_tab_internal(&mut self, id: u64, force_critical: bool, cx: &mut Context<Self>) {
        // An agent, call, drag, floating video, or extension may have started
        // using the tab since it was asked or queued for sleeping.
        if self.shows_tab(id)
            || self.agent_needs(id, cx)
            || self.dragging_tab == Some(id)
            || self.floated.contains(&id)
        {
            return;
        }
        let window_id = self.browser_window_id(cx);
        let app: &App = cx;
        let guarded = self.all_tabs().find(|tab| tab.id == id).is_some_and(|tab| {
            let in_call = tab
                .webview
                .as_ref()
                .is_some_and(|webview| webview.read(app).media_access().any());
            let ext_held = self.extension_holds(tab, window_id, app);
            let playing_audio = !force_critical && self.page_ui.audio.is_audible(id);
            let notifies = !force_critical
                && tab.webview.as_ref().is_some_and(|webview| {
                    origin_of(&webview.read(app).url()).is_some_and(|origin| {
                        let answer = self.notifications_answer(&origin);
                        Permission::of(Some(&origin), answer) == Permission::Granted
                    })
                });
            in_call || ext_held || playing_audio || notifies
        });
        if guarded {
            return;
        }
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        let (url, title) = (tab.url(cx), tab.title(cx));
        let Some(webview) = tab.webview.take() else {
            return;
        };
        // Its DevTools session goes with the page; the next agent call
        // attaches afresh and is told the page was reloaded.
        if let Some(target) = webview.read(cx).target_id() {
            crate::agent::page::Page::evict(&target);
        }
        webview.read(cx).set_hidden(true);
        tab.title = title;
        if tab.pinned {
            tab.resume_url = Some(url);
        } else {
            tab.url = url;
        }
        self.idle.slept.insert(id);
        log::debug!(target: "tabs", "tab {id} went to sleep");
        cx.notify();
    }

    /// Freezes a background tab via `Page.setWebLifecycleState("frozen")`,
    /// keeping its JS execution context and scroll/DOM state intact.
    fn freeze_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.shows_tab(id) || self.agent_needs(id, cx) {
            return;
        }
        let Some(webview) = self
            .all_tabs()
            .find(|tab| tab.id == id)
            .and_then(|tab| tab.webview.as_ref())
        else {
            return;
        };
        if webview.read(cx).freeze() {
            log::debug!(target: "tabs", "tab {id} froze");
        }
    }

    /// Drops any pre-warmed spare agent tab and cancels any pending warm-up task.
    pub(crate) fn evict_spare_agent_tab(&mut self, cx: &mut Context<Self>) {
        let _ = cx;
        self.idle.spare_warm_task = None;
        self.idle.spare_agent_tab = None;
    }

    /// Responds to a macOS memory-pressure notification by asking/freezing
    /// background tabs on `Warning` or immediately sleeping them on `Critical`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn on_memory_pressure(
        &mut self,
        level: crate::memory_pressure::Level,
        cx: &mut Context<Self>,
    ) {
        self.evict_spare_agent_tab(cx);
        match level {
            crate::memory_pressure::Level::Warning => {
                let now = unix_now();
                let uses = self.tab_uses(cx);
                // Asked first, as any tab going to sleep is: one with
                // something to lose stays, and only `Critical` overrides it.
                for id in over_the_cap_with_limit(&uses, WARN_PRESSURE_CAP) {
                    if !self.idle.asked.contains(&id) && !self.idle.is_busy(id, now) {
                        self.ask_if_idle(id, cx);
                    }
                    if self.idle.asked.contains(&id) {
                        self.idle
                            .pressure_asked
                            .entry(id)
                            .or_insert_with(Instant::now);
                    }
                }
                for tab in &uses {
                    if can_freeze(tab) && !self.idle.asked.contains(&tab.id) {
                        self.freeze_tab(tab.id, cx);
                    }
                }
                let idle_agent_tabs = self.idle_agent_space_tabs(cx);
                for id in to_sleep_cold(&idle_agent_tabs) {
                    self.sleep_tab(id, cx);
                }
                self.clear_space_previews_if_not_overview(cx);
            }
            crate::memory_pressure::Level::Critical => {
                let window_id = self.browser_window_id(cx);
                let mut ids = Vec::new();
                for (index, space) in self.spaces.iter().enumerate() {
                    let in_active_space = index == self.current;
                    for tab in space.favorites.iter().chain(&space.tabs) {
                        let use_info = self.tab_use(tab, in_active_space, window_id, cx);
                        if use_info.loaded
                            && !use_info.in_use
                            && !use_info.in_call
                            && !use_info.crashed
                            && !use_info.held
                            && !self.agent_needs(use_info.id, cx)
                        {
                            ids.push(use_info.id);
                        }
                    }
                }
                for id in ids {
                    self.sleep_tab_internal(id, true, cx);
                }
                self.clear_space_previews_if_not_overview(cx);
            }
        }
    }
}

/// Splits the tabs asked under memory pressure into those whose silence now
/// counts as nothing to lose (unanswered, and asked at least
/// `PRESSURE_ANSWER_WINDOW` ago) and those still waiting for an answer. A tab
/// that answered is in neither.
fn split_pressure_asks(
    pressure_asked: HashMap<u64, Instant>,
    unanswered: &HashSet<u64>,
    now: Instant,
) -> (Vec<u64>, HashMap<u64, Instant>) {
    let mut due = Vec::new();
    let mut waiting = HashMap::new();
    for (id, asked_at) in pressure_asked {
        if !unanswered.contains(&id) {
            continue;
        }
        if now.saturating_duration_since(asked_at) >= PRESSURE_ANSWER_WINDOW {
            due.push(id);
        } else {
            waiting.insert(id, asked_at);
        }
    }
    due.sort_unstable();
    (due, waiting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_ask_just_before_a_look_waits_for_its_answer() {
        let now = Instant::now();
        let asked = HashMap::from([
            (1, now - PRESSURE_ANSWER_WINDOW),     // had its window: due
            (2, now - Duration::from_millis(5)),   // asked just now: waits
            (3, now - PRESSURE_ANSWER_WINDOW * 3), // answered: dropped
        ]);
        let unanswered = HashSet::from([1, 2]);
        let (due, waiting) = split_pressure_asks(asked, &unanswered, now);
        assert_eq!(due, [1]);
        assert_eq!(waiting.keys().copied().collect::<Vec<_>>(), [2]);
    }

    const HOUR: Duration = Duration::from_secs(3600);
    const NOW: u64 = 1_800_000_000;
    const CAP: usize = 6;

    fn over_the_cap(tabs: &[TabUse]) -> Vec<u64> {
        over_the_cap_with_limit(tabs, CAP)
    }

    /// A loaded Today tab in the background of the active Space, last used `hours` ago.
    fn tab(id: u64, hours: u64) -> TabUse {
        TabUse {
            id,
            pinned: false,
            in_use: false,
            loaded: true,
            in_call: false,
            notifies: false,
            crashed: false,
            held: false,
            frozen: false,
            playing_audio: false,
            in_active_space: true,
            last_used: NOW - hours * 3600,
            inactive_elapsed: Duration::from_secs(hours * 3600),
        }
    }

    const MINUTE: u64 = 60;
    const SPACE_LIMIT: Option<Duration> = Some(Duration::from_secs(10 * MINUTE));

    /// A Space no window shows, with no agent, last used `minutes` ago.
    fn space(minutes: u64) -> SpaceUse {
        SpaceUse {
            shown: false,
            last_used: Some(NOW - minutes * MINUTE),
            agent: None,
        }
    }

    fn working(quiet_minutes: u64) -> Option<AgentUse> {
        Some(AgentUse::Working {
            quiet_for: Duration::from_secs(quiet_minutes * MINUTE),
            calling: false,
        })
    }

    #[test]
    fn a_space_the_person_left_long_enough_ago_goes_cold() {
        assert!(is_cold(&space(10), SPACE_LIMIT, NOW));
        assert!(is_cold(&space(600), SPACE_LIMIT, NOW));
        assert!(!is_cold(&space(9), SPACE_LIMIT, NOW));
    }

    #[test]
    fn a_space_a_window_shows_never_goes_cold() {
        let shown = SpaceUse {
            shown: true,
            ..space(600)
        };
        assert!(!is_cold(&shown, SPACE_LIMIT, NOW));
    }

    #[test]
    fn an_agent_at_work_keeps_its_space_warm_until_it_goes_quiet() {
        let recent = SpaceUse {
            agent: working(1),
            ..space(600)
        };
        assert!(!is_cold(&recent, SPACE_LIMIT, NOW));
        // 5 minutes quiet is not enough when space_sleep_minutes is 10 minutes.
        let five_min = SpaceUse {
            agent: working(5),
            ..space(600)
        };
        assert!(!is_cold(&five_min, SPACE_LIMIT, NOW));
        // Full 10 minutes quiet from both user and agent allows cold sleep.
        let quiet = SpaceUse {
            agent: working(10),
            ..space(600)
        };
        assert!(is_cold(&quiet, SPACE_LIMIT, NOW));
        // User left recently (5 min ago), agent quiet for 60 min: still warm.
        let user_recent = SpaceUse {
            agent: working(60),
            ..space(5)
        };
        assert!(!is_cold(&user_recent, SPACE_LIMIT, NOW));
        // However long since its last call began, one still under way is work.
        let calling = SpaceUse {
            agent: Some(AgentUse::Working {
                quiet_for: Duration::from_secs(60 * MINUTE),
                calling: true,
            }),
            ..space(600)
        };
        assert!(!is_cold(&calling, SPACE_LIMIT, NOW));
    }

    #[test]
    fn a_space_whose_agent_has_gone_goes_cold() {
        let finished = SpaceUse {
            agent: Some(AgentUse::Finished),
            ..space(10)
        };
        assert!(is_cold(&finished, SPACE_LIMIT, NOW));
    }

    #[test]
    fn a_space_the_person_has_taken_over_is_in_use() {
        let taken = SpaceUse {
            agent: Some(AgentUse::TakenOver),
            ..space(600)
        };
        assert!(!is_cold(&taken, SPACE_LIMIT, NOW));
    }

    #[test]
    fn with_space_sleep_off_no_space_goes_cold() {
        assert!(!is_cold(&space(100_000), None, NOW));
        let finished = SpaceUse {
            agent: Some(AgentUse::Finished),
            last_used: None,
            ..space(0)
        };
        assert!(!is_cold(&finished, None, NOW));
    }

    #[test]
    fn a_cold_space_sleeps_its_loaded_tabs_without_waiting_for_their_own_timer() {
        let tabs = [
            tab(1, 0),
            TabUse {
                pinned: true,
                ..tab(2, 0)
            },
            TabUse {
                loaded: false,
                ..tab(3, 0)
            },
        ];
        assert_eq!(to_sleep_cold(&tabs), [1, 2]);
    }

    #[test]
    fn in_a_cold_space_a_pinned_tab_that_notifies_stays_awake() {
        let tabs = [
            TabUse {
                pinned: true,
                notifies: true,
                ..tab(1, 99)
            },
            tab(2, 99),
        ];
        assert_eq!(to_sleep_cold(&tabs), [2]);
    }

    #[test]
    fn in_a_cold_space_a_tab_an_agent_holds_stays_awake() {
        let tabs = [
            TabUse {
                held: true,
                ..tab(1, 99)
            },
            tab(2, 99),
        ];
        assert_eq!(to_sleep_cold(&tabs), [2]);
        // Nor does the per-tab timer or the cap put it to sleep.
        assert_eq!(to_sleep(&tabs, HOUR), [2]);
    }

    #[test]
    fn in_a_cold_space_calls_crashes_and_tabs_in_use_stay_awake() {
        let tabs = [
            TabUse {
                in_call: true,
                ..tab(1, 99)
            },
            TabUse {
                crashed: true,
                ..tab(2, 99)
            },
            TabUse {
                in_use: true,
                ..tab(3, 99)
            },
        ];
        assert!(to_sleep_cold(&tabs).is_empty());
    }

    #[test]
    fn a_today_tab_archives_once_it_has_gone_unused_long_enough() {
        let tabs = [tab(1, 13), tab(2, 12), tab(3, 11)];
        assert_eq!(to_archive(&tabs, 12 * HOUR, NOW), [1, 2]);
    }

    #[test]
    fn a_sleeping_tab_archives_too() {
        let tabs = [TabUse {
            loaded: false,
            ..tab(1, 13)
        }];
        assert_eq!(to_archive(&tabs, 12 * HOUR, NOW), [1]);
    }

    #[test]
    fn pins_and_tabs_in_use_never_archive() {
        let tabs = [
            TabUse {
                pinned: true,
                ..tab(1, 99)
            },
            TabUse {
                in_use: true,
                ..tab(2, 99)
            },
            TabUse {
                in_call: true,
                ..tab(3, 99)
            },
        ];
        assert!(to_archive(&tabs, 12 * HOUR, NOW).is_empty());
    }

    #[test]
    fn a_clock_set_back_makes_nothing_look_old() {
        let tabs = [tab(1, 0)];
        assert!(to_archive(&tabs, HOUR, NOW - 3600).is_empty());
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn a_background_tab_sleeps_whether_it_is_pinned_or_not_unless_it_notifies() {
        let tabs = [
            tab(1, 2),
            TabUse {
                pinned: true,
                ..tab(2, 2)
            },
            tab(3, 0),
            TabUse {
                pinned: true,
                notifies: true,
                ..tab(4, 2)
            },
        ];
        assert_eq!(to_sleep(&tabs, HOUR), [1, 2]);
    }

    #[test]
    fn a_tab_that_shows_notifications_never_sleeps() {
        let tabs = [
            TabUse {
                pinned: true,
                notifies: true,
                ..tab(1, 99)
            },
            TabUse {
                notifies: true,
                ..tab(2, 99)
            },
        ];
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn tabs_that_show_notifications_are_left_out_of_the_cap() {
        let mut tabs: Vec<TabUse> = (0..9).map(|id| tab(id, id)).collect();
        for notifying in &mut tabs[CAP..] {
            notifying.notifies = true;
        }
        assert!(over_the_cap(&tabs).is_empty());
        tabs[0].notifies = true;
        tabs.push(tab(9, 9));
        assert!(over_the_cap(&tabs).is_empty());
    }

    #[test]
    fn the_active_tab_and_calls_never_sleep() {
        let tabs = [
            TabUse {
                in_use: true,
                ..tab(1, 99)
            },
            TabUse {
                in_call: true,
                ..tab(2, 99)
            },
        ];
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn a_tab_with_no_page_has_nothing_to_unload() {
        let tabs = [TabUse {
            loaded: false,
            ..tab(1, 99)
        }];
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn a_crashed_tab_stays_as_it_is() {
        let tabs = [TabUse {
            crashed: true,
            ..tab(1, 99)
        }];
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn past_the_cap_the_least_recently_used_sleep_early() {
        let tabs: Vec<TabUse> = (0..9).map(|id| tab(id, id)).collect();
        assert_eq!(over_the_cap(&tabs), [6, 7, 8]);
        assert!(over_the_cap(&tabs[..CAP]).is_empty());
    }

    #[test]
    fn sleeping_tabs_do_not_count_toward_the_cap() {
        let mut tabs: Vec<TabUse> = (0..7).map(|id| tab(id, id)).collect();
        tabs[0].loaded = false;
        assert!(over_the_cap(&tabs).is_empty());
    }

    #[test]
    fn pinned_tabs_are_left_out_of_the_cap() {
        let mut tabs: Vec<TabUse> = (0..9).map(|id| tab(id, id)).collect();
        for pinned in &mut tabs[CAP..] {
            pinned.pinned = true;
        }
        assert!(over_the_cap(&tabs).is_empty());
        tabs[0].pinned = true;
        tabs.push(tab(9, 9));
        assert!(over_the_cap(&tabs).is_empty());
        tabs.push(tab(10, 10));
        assert_eq!(over_the_cap(&tabs), [10]);
    }

    #[test]
    fn past_the_cap_tabs_in_use_calls_and_crashes_stay() {
        let mut tabs: Vec<TabUse> = (0..10).map(|id| tab(id, id)).collect();
        tabs[9].in_use = true;
        tabs[8].in_call = true;
        tabs[7].crashed = true;
        // The tab in use takes a place among the six, pushing 5 out.
        assert_eq!(over_the_cap(&tabs), [5, 6]);
    }

    #[test]
    fn can_freeze_excludes_unloaded_frozen_audio_and_awake_tabs() {
        assert!(can_freeze(&tab(1, 1)));

        assert!(!can_freeze(&TabUse {
            loaded: false,
            ..tab(2, 1)
        }));
        assert!(!can_freeze(&TabUse {
            frozen: true,
            ..tab(3, 1)
        }));
        assert!(!can_freeze(&TabUse {
            playing_audio: true,
            ..tab(4, 1)
        }));
        assert!(!can_freeze(&TabUse {
            in_use: true,
            ..tab(5, 1)
        }));
        assert!(!can_freeze(&TabUse {
            in_call: true,
            ..tab(6, 1)
        }));
        assert!(!can_freeze(&TabUse {
            notifies: true,
            ..tab(7, 1)
        }));
        assert!(!can_freeze(&TabUse {
            crashed: true,
            ..tab(8, 1)
        }));
        assert!(!can_freeze(&TabUse {
            held: true,
            ..tab(9, 1)
        }));
        assert!(can_freeze(&TabUse {
            pinned: true,
            ..tab(10, 1)
        }));
    }

    #[test]
    fn to_freeze_uses_tab_delay_for_active_space_and_space_delay_for_other_spaces() {
        assert_eq!(SPACE_FREEZE_DELAY, Duration::from_secs(120));

        let mut active_fresh = tab(1, 0);
        active_fresh.inactive_elapsed = Duration::from_secs(60);
        active_fresh.in_active_space = true;

        let mut active_due = tab(2, 0);
        active_due.inactive_elapsed = Duration::from_secs(120);
        active_due.in_active_space = true;

        let mut other_fresh = tab(3, 0);
        other_fresh.inactive_elapsed = Duration::from_secs(119);
        other_fresh.in_active_space = false;

        let mut other_due = tab(4, 0);
        other_due.inactive_elapsed = Duration::from_secs(120);
        other_due.in_active_space = false;

        let mut other_audio = tab(5, 0);
        other_audio.inactive_elapsed = Duration::from_secs(300);
        other_audio.in_active_space = false;
        other_audio.playing_audio = true;

        let tabs = [
            active_fresh,
            active_due,
            other_fresh,
            other_due,
            other_audio,
        ];
        assert_eq!(
            to_freeze(&tabs, TAB_FREEZE_DELAY, SPACE_FREEZE_DELAY),
            [2, 4]
        );
    }

    #[test]
    fn over_the_cap_with_limit_enforces_arbitrary_cap() {
        let mut tabs: Vec<TabUse> = (0..6).map(|id| tab(id, id)).collect();
        tabs[5].in_use = true;
        // With cap = WARN_PRESSURE_CAP (3), tab 5 (in_use), 0, 1 stay; 2, 3, 4 sleep.
        assert_eq!(over_the_cap_with_limit(&tabs, WARN_PRESSURE_CAP), [2, 3, 4]);
    }

    #[test]
    fn a_tab_playing_sound_never_sleeps_even_from_a_cross_site_frame() {
        // `playing_audio` comes from every frame's own report, so it covers
        // what the page's question cannot see into.
        let mut audible = tab(1, 1000);
        audible.playing_audio = true;
        let quiet = tab(2, 1000);
        let tabs = [audible, quiet];
        assert_eq!(to_sleep(&tabs, HOUR), [2]);
        assert_eq!(over_the_cap_with_limit(&tabs, 0), [2]);
        assert_eq!(to_sleep_cold(&tabs), [2]);
    }

    #[test]
    fn the_question_is_a_message_the_app_will_hear() {
        let script = format!("{ANSWER_PREFIX:?} + {HAS_WORK_IN_IT}");
        let script = gpui_cef::post_message_script(&script);
        assert!(script.starts_with("console.debug(\"gpui-cef:message:\""));
        assert!(script.contains("\"orbit-idle:\" + (() =>"));
    }

    #[test]
    fn has_work_in_it_traverses_open_shadow_dom_and_checks_checked_state() {
        assert!(HAS_WORK_IN_IT.contains("rootBusy(d, 0)"));
        assert!(HAS_WORK_IN_IT.contains("el.shadowRoot"));
        assert!(HAS_WORK_IN_IT.contains("shadowDepth >= 8"));
        assert!(HAS_WORK_IN_IT.contains("f.checked !== f.defaultChecked"));

        let driver = format!(
            r#"
const assert = require('node:assert/strict');
function makeRoot({{ media = [], pip = null, fields = [], all = [] }} = {{}}) {{
  return {{
    pictureInPictureElement: pip,
    querySelectorAll(sel) {{
      if (sel === 'audio, video') return media;
      if (sel === 'textarea, input') return fields;
      if (sel === '*') return all;
      return [];
    }},
  }};
}}
function evalWithDoc(doc) {{
  globalThis.window = {{ document: doc, frames: [] }};
  return ({expr});
}}
const cleanField = (type = 'text', value = 'a', defaultValue = 'a') => ({{
  type, value, defaultValue, checked: false, defaultChecked: false,
}});
const dirtyField = (type = 'textarea', value = 'draft', defaultValue = '') => ({{
  type, value, defaultValue, checked: false, defaultChecked: false,
}});
const dirtyCheck = (type = 'checkbox') => ({{
  type, value: 'on', defaultValue: 'on', checked: true, defaultChecked: false,
}});
const dirtyRadio = () => dirtyCheck('radio');

// clean open shadow DOM textarea -> false
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{ fields: [cleanField('textarea', '', '')] }}) }}],
}})), false);
// dirty open shadow DOM textarea -> true
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{ fields: [dirtyField()] }}) }}],
}})), true);
// dirty nested open shadow DOM textarea -> true
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{
    all: [{{ shadowRoot: makeRoot({{ fields: [dirtyField()] }}) }}],
  }}) }}],
}})), true);
// dirty checkbox & radio in open shadow DOM -> true
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{ fields: [dirtyCheck()] }}) }}],
}})), true);
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{ fields: [dirtyRadio()] }}) }}],
}})), true);
// dirty regular DOM textarea -> true
assert.equal(evalWithDoc(makeRoot({{ fields: [dirtyField()] }})), true);
"#,
            expr = HAS_WORK_IN_IT
        );

        let Ok(output) = std::process::Command::new("node")
            .args(["-e", &driver])
            .output()
        else {
            return;
        };
        assert!(
            output.status.success(),
            "node HAS_WORK_IN_IT test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn has_work_in_it_detects_modified_select_elements() {
        assert!(HAS_WORK_IN_IT.contains("selectChanged"));
        assert!(HAS_WORK_IN_IT.contains("querySelectorAll('select')"));
        assert!(HAS_WORK_IN_IT.contains("o.selected !== o.defaultSelected"));
        assert!(HAS_WORK_IN_IT.contains("OPTGROUP"));

        let driver = format!(
            r#"
const assert = require('node:assert/strict');
function makeRoot({{ media = [], pip = null, fields = [], selects = [], all = [] }} = {{}}) {{
  return {{
    pictureInPictureElement: pip,
    querySelectorAll(sel) {{
      if (sel === 'audio, video') return media;
      if (sel === 'textarea, input') return fields;
      if (sel === 'select') return selects;
      if (sel === '*') return all;
      return [];
    }},
  }};
}}
function evalWithDoc(doc) {{
  globalThis.window = {{ document: doc, frames: [] }};
  return ({expr});
}}
const opt = (selected, defaultSelected = false, disabled = false, parentElement = null) => ({{
  selected, defaultSelected, disabled, parentElement,
}});
const disabledGroup = {{ tagName: 'OPTGROUP', disabled: true }};
const enabledGroup = {{ tagName: 'OPTGROUP', disabled: false }};
const makeSelect = (options, selectedIndex, {{ multiple = false, disabled = false }} = {{}}) => ({{
  options, selectedIndex, multiple, disabled,
}});

// disabled select is ignored even if selectedIndex differs
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false, true), opt(true, false)], 1, {{ disabled: true }})],
}})), false);

// single-select with explicit defaultSelected: unchanged vs changed
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false, false), opt(true, true)], 1)],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(true, false), opt(false, true)], 0)],
}})), true);

// single-select with multiple defaultSelected: last defaultSelected wins
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false, true), opt(true, true)], 1)],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(true, true), opt(false, true)], 0)],
}})), true);

// single-select with no defaultSelected: first non-disabled option wins
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([
    opt(false, false, true),
    opt(false, false, false, disabledGroup),
    opt(true, false, false, enabledGroup),
    opt(false, false),
  ], 2)],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([
    opt(false, false, true),
    opt(false, false, false, disabledGroup),
    opt(false, false, false, enabledGroup),
    opt(true, false),
  ], 3)],
}})), true);

// single-select where all options are disabled -> def = -1, selectedIndex = -1 -> false
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false, false, true), opt(false, false, false, disabledGroup)], -1)],
}})), false);

// multi-select: unchanged vs changed
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(true, true), opt(false, false)], 0, {{ multiple: true }})],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(true, true), opt(true, false)], 0, {{ multiple: true }})],
}})), true);

// modified select inside open shadow DOM -> true
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{
    selects: [makeSelect([opt(false, true), opt(true, false)], 1)],
  }}) }}],
}})), true);
"#,
            expr = HAS_WORK_IN_IT
        );

        let Ok(output) = std::process::Command::new("node")
            .args(["-e", &driver])
            .output()
        else {
            return;
        };
        assert!(
            output.status.success(),
            "node HAS_WORK_IN_IT select test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn held_tabs_are_protected_from_freezing_and_sleeping() {
        let mut held_tab = tab(1, 1000);
        held_tab.held = true;
        held_tab.in_active_space = true;

        let mut unheld_tab = tab(2, 1000);
        unheld_tab.in_active_space = true;

        let tabs = [held_tab, unheld_tab];
        assert!(!can_freeze(&tabs[0]));
        assert_eq!(to_freeze(&tabs, TAB_FREEZE_DELAY, SPACE_FREEZE_DELAY), [2]);
        assert_eq!(over_the_cap_with_limit(&tabs, 0), [2]);
    }

    #[test]
    fn to_freeze_excludes_asked_tabs_in_same_tick() {
        let tabs = [tab(1, 1), tab(2, 1)];
        let asked = HashSet::from([1]);
        let busy = HashMap::new();
        assert_eq!(
            to_freeze_eligible(
                &tabs,
                TAB_FREEZE_DELAY,
                SPACE_FREEZE_DELAY,
                NOW,
                &asked,
                &busy,
            ),
            [2]
        );
    }

    #[test]
    fn busy_backoff_prevents_30s_freeze_and_probe_thrashing() {
        let mut idle = IdleTabs::default();
        let tabs = [tab(1, 1), tab(2, 1)];
        idle.mark_busy(1, NOW);

        // 30s later (next tick): tab 1 is still in backoff and must not be
        // re-frozen or re-probed.
        assert!(idle.is_busy(1, NOW + 30));
        assert!(idle.is_busy(1, NOW + BUSY_BACKOFF.as_secs() - 1));
        assert_eq!(
            to_freeze_eligible(
                &tabs,
                TAB_FREEZE_DELAY,
                SPACE_FREEZE_DELAY,
                NOW + 30,
                &idle.asked,
                &idle.busy_until,
            ),
            [2]
        );

        // Once BUSY_BACKOFF expires, tab 1 becomes eligible again.
        let after_backoff = NOW + BUSY_BACKOFF.as_secs();
        assert!(!idle.is_busy(1, after_backoff));
        assert_eq!(
            to_freeze_eligible(
                &tabs,
                TAB_FREEZE_DELAY,
                SPACE_FREEZE_DELAY,
                after_backoff,
                &idle.asked,
                &idle.busy_until,
            ),
            [1, 2]
        );

        // Pruning drops closed tabs and expired backoff entries.
        idle.mark_busy(1, NOW);
        idle.mark_busy(2, NOW);
        let existing = HashSet::from([1]);
        idle.prune(&existing, NOW + 30);
        assert!(idle.busy_until.contains_key(&1));
        assert!(!idle.busy_until.contains_key(&2));
        idle.prune(&existing, after_backoff);
        assert!(idle.busy_until.is_empty());
    }

    #[test]
    fn playing_audio_stays_awake_and_is_protected_under_warning_cap() {
        let mut audio_tab = tab(1, 24);
        audio_tab.playing_audio = true;
        let quiet_tab = tab(2, 24);

        assert!(audio_tab.stays_awake());
        assert!(!can_freeze(&audio_tab));

        let tabs = [audio_tab, quiet_tab];
        assert_eq!(over_the_cap_with_limit(&tabs, 0), [2]);
        assert_eq!(to_sleep(&tabs, HOUR), [2]);
        assert_eq!(to_sleep_cold(&tabs), [2]);
        assert_eq!(to_archive(&tabs, 12 * HOUR, NOW), [2]);

        // Under Warning cap (3), a background music tab older than the cap stays loaded.
        let mut pool: Vec<TabUse> = (0..6).map(|id| tab(id, id)).collect();
        pool[5].playing_audio = true;
        assert_eq!(over_the_cap_with_limit(&pool, WARN_PRESSURE_CAP), [3, 4]);
    }

    #[test]
    fn on_idle_answer_does_not_sleep_ineligible_or_pinned_tab() {
        // Tab asked by to_archive with tab_sleep_minutes = None, then pinned
        // before its "false" answer arrived: must stay awake (Keep), not Sleep.
        let pinned_tab = TabUse {
            pinned: true,
            ..tab(1, 24)
        };
        assert_eq!(
            decide_idle_answer(1, &[pinned_tab], &[], Some(12 * HOUR), None, NOW),
            IdleAnswerAction::Keep
        );

        // Tab asked by to_archive that became held before answering: Keep.
        let held_tab = TabUse {
            held: true,
            ..tab(2, 24)
        };
        assert_eq!(
            decide_idle_answer(2, &[held_tab], &[], Some(12 * HOUR), Some(HOUR), NOW),
            IdleAnswerAction::Keep
        );

        // Unpinned overdue tab with archive enabled: Archive.
        let overdue_today = tab(3, 24);
        assert_eq!(
            decide_idle_answer(3, &[overdue_today], &[], Some(12 * HOUR), None, NOW),
            IdleAnswerAction::Archive
        );

        // Eligible tab under sleep timer: Sleep; ineligible (notifies): Keep.
        let sleepy_tab = tab(4, 2);
        let notifying_tab = TabUse {
            notifies: true,
            ..tab(5, 2)
        };
        assert_eq!(
            decide_idle_answer(4, &[sleepy_tab], &[], None, Some(HOUR), NOW),
            IdleAnswerAction::Sleep
        );
        assert_eq!(
            decide_idle_answer(5, &[notifying_tab], &[], None, Some(HOUR), NOW),
            IdleAnswerAction::Keep
        );

        // Cold agent Space tab: Sleep only if still in sleep_ids.
        assert_eq!(
            decide_idle_answer(6, &[], &[6], None, None, NOW),
            IdleAnswerAction::Sleep
        );
        assert_eq!(
            decide_idle_answer(6, &[], &[], None, None, NOW),
            IdleAnswerAction::Keep
        );
    }

    #[test]
    fn a_tab_asked_under_memory_pressure_sleeps_however_recently_used() {
        // Used a minute ago, so neither the 2h timer nor the archive wants
        // it; asked because memory is short, an answer of nothing to lose
        // still puts it to sleep.
        let fresh = TabUse {
            last_used: NOW - 60,
            ..tab(7, 0)
        };
        let timer = Some(2 * HOUR);
        assert_eq!(
            decide_idle_answer(7, &[fresh], &[], Some(12 * HOUR), timer, NOW),
            IdleAnswerAction::Keep
        );
        assert_eq!(
            decide_idle_answer(7, &[fresh], &[7], Some(12 * HOUR), timer, NOW),
            IdleAnswerAction::Sleep
        );
    }

    #[test]
    fn notifying_tabs_are_exempt_from_archiving() {
        let notifying = TabUse {
            notifies: true,
            ..tab(1, 48)
        };
        let regular = tab(2, 48);
        assert_eq!(to_archive(&[notifying, regular], 12 * HOUR, NOW), [2]);
    }

    #[test]
    fn freeze_and_sleep_use_monotonic_inactive_elapsed_not_wall_clock() {
        // Wall-clock `last_used` jumped far ahead (e.g. macOS lid-close sleep),
        // but `inactive_elapsed` is only 30s: must neither freeze nor sleep.
        let lid_slept = TabUse {
            last_used: NOW - 24 * 3600,
            inactive_elapsed: Duration::from_secs(30),
            ..tab(1, 0)
        };
        assert!(to_freeze(&[lid_slept], TAB_FREEZE_DELAY, SPACE_FREEZE_DELAY).is_empty());
        assert!(to_sleep(&[lid_slept], HOUR).is_empty());
        // Wall-clock `to_archive` still uses `last_used`.
        assert_eq!(to_archive(&[lid_slept], 12 * HOUR, NOW), [1]);
    }

    #[test]
    fn clear_pending_probe_removes_asked_and_pressure_asked() {
        let mut idle = IdleTabs::default();
        idle.asked.insert(1);
        idle.asked.insert(2);
        idle.pressure_asked.insert(1, Instant::now());
        idle.pressure_asked.insert(2, Instant::now());

        idle.clear_pending_probe(1);
        assert!(!idle.asked.contains(&1));
        assert!(!idle.pressure_asked.contains_key(&1));
        assert!(idle.asked.contains(&2));
        assert!(idle.pressure_asked.contains_key(&2));
    }

    #[test]
    fn unanswered_pressure_probe_enters_backoff_instead_of_blind_discard() {
        let mut idle = IdleTabs::default();
        let now_inst = Instant::now();
        idle.asked.insert(1);
        idle.pressure_asked
            .insert(1, now_inst - PRESSURE_ANSWER_WINDOW);
        let unanswered = std::mem::take(&mut idle.asked);
        let (due, waiting) = split_pressure_asks(
            std::mem::take(&mut idle.pressure_asked),
            &unanswered,
            now_inst,
        );
        assert_eq!(due, [1]);
        assert!(waiting.is_empty());
        for id in due {
            idle.mark_busy(id, NOW);
        }
        assert!(idle.is_busy(1, NOW + 30));
        assert!(!idle.is_busy(1, NOW + BUSY_BACKOFF.as_secs()));
    }

    #[test]
    fn is_task_space_distinguishes_task_spaces_from_borrowed_user_spaces() {
        let mut user_space = crate::browser::Space::new(1, "", "", crate::style::theme_preset(0));
        assert!(!user_space.is_task_space());
        assert!(!user_space.is_agent_controlled());

        let mut control = crate::browser::agent::SpaceControl::for_test(false);
        user_space.control = Some(control);
        assert!(user_space.is_agent_controlled());
        assert!(!user_space.is_task_space());

        control = crate::browser::agent::SpaceControl::for_test(true);
        user_space.control = Some(control);
        assert!(user_space.is_agent_controlled());
        assert!(user_space.is_task_space());
    }
}
