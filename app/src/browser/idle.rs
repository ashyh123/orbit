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
//! it plays, text typed into its forms, a focused or edited rich-text editor
//! (`contenteditable`, `designMode`) and an `onbeforeunload` handler keep it
//! awake, in its own document and in every same-origin frame inside it. Sound
//! from frames of other sites counts too, through what `audio.js` reports for
//! each frame; Web Audio and `addEventListener("beforeunload")` cannot be
//! seen from here. An unanswered pressure probe enters backoff.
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
pub(super) use orbit_browser_core::idle::AgentUse;
use orbit_browser_core::idle::{
    agent_lets_go, can_freeze, decide_idle_answer, is_busy, is_cold, over_the_cap_with_limit,
    split_pressure_asks, to_archive, to_freeze_eligible, to_sleep, to_sleep_cold, IdleAnswerAction,
    SpaceUse, TabUse, ANSWER_PREFIX, BUSY_BACKOFF, HAS_WORK_IN_IT, SPACE_FREEZE_DELAY,
    TAB_FREEZE_DELAY, TICK, WARN_PRESSURE_CAP,
};

use super::{BrowserWindow, Tab};
use crate::{notifications::Permission, page_channel::origin_of, session::unix_now};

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
            .filter(|(_, space)| !space.is_task_space() && !space.keep_warm)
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
            .filter(|&index| self.spaces[index].is_task_space() && !self.spaces[index].keep_warm)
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
                self.spaces[index].is_task_space()
                    && !self.spaces[index].keep_warm
                    && agent_lets_go(self.space_use(index, cx).agent)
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
        if !force_critical
            && self
                .find_tab(id)
                .or_else(|| self.find_favorite(id))
                .is_some_and(|(space_idx, _)| self.spaces[space_idx].keep_warm)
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
        if self.shows_tab(id)
            || self.agent_needs(id, cx)
            || self
                .find_tab(id)
                .or_else(|| self.find_favorite(id))
                .is_some_and(|(space_idx, _)| self.spaces[space_idx].keep_warm)
        {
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
#[cfg(test)]
mod tests {
    use super::*;
    use orbit_browser_core::idle::PRESSURE_ANSWER_WINDOW;

    const NOW: u64 = 1_800_000_000;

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

    #[test]
    fn the_question_is_a_message_the_app_will_hear() {
        let script = format!("{ANSWER_PREFIX:?} + {HAS_WORK_IN_IT}");
        let script = gpui_cef::post_message_script(&script);
        assert!(script.starts_with("console.debug(\"gpui-cef:message:\""));
        assert!(script.contains("\"orbit-idle:\" + (() =>"));
    }

    #[test]
    fn busy_backoff_prevents_30s_freeze_and_probe_thrashing() {
        let mut idle = IdleTabs::default();
        let tabs = [tab(1, 1), tab(2, 1)];
        idle.mark_busy(1, NOW);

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
