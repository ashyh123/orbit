//! Asking a window's pages before the window goes: on Quit and on closing the
//! window, each page that may have something to say gets its
//! `beforeunload`, as closing one tab does (`page_requests`). If the user
//! chooses to stay on any of them, nothing goes.
//!
//! A page only gets to put up "Leave site?" once the user has done something
//! in it (Chromium's sticky user activation), so a page is first asked
//! whether it has been used; one that has not is left alone. A page that does
//! not answer that in time is asked anyway. Asking runs the page's
//! `beforeunload`, and once it agrees, its `unload` too: a page that agreed
//! stays open but has said goodbye, should the user then stay on another.
//!
//! The pages of an agent's Space are not asked: what is typed there is the
//! agent's, and its pages must not hold up the user's Quit.
//!
//! A page asked that neither agrees nor asks the user within
//! `page_requests::CLOSE_TIMEOUT` counts as agreeing, so a hung page
//! cannot hold up Quit for ever. One asking the user waits for the user.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use futures::channel::oneshot;
use gpui::{App, Context, Window};
use gpui_cef::{PageAnswer, Webview};

use super::{page_requests::is_leave_prompt, BrowserWindow};

/// How long a page gets to say whether it has been used before it is asked
/// anyway.
const PROBE_TIMEOUT: Duration = Duration::from_millis(800);
/// What a page's answer starts with, among its messages.
const ANSWER_PREFIX: &str = "orbit-leave:";
/// Whether the user has done anything in the page, or in any frame in it: a
/// frame's activation reaches all the frames above it.
const HAS_BEEN_USED: &str =
    "Boolean(navigator.userActivation && navigator.userActivation.hasBeenActive)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Asked whether it has been used, with no answer yet.
    Probing,
    /// Its `beforeunload` is running, or waiting on the user.
    Asked,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum LeaveScope {
    #[default]
    Window,
    Subset,
}

/// One window's pages being asked whether the window may go.
#[derive(Default)]
pub(super) struct Leaving {
    /// A check is under way.
    active: bool,
    /// Whether the active check covers the whole window or only a subset.
    scope: LeaveScope,
    /// The `(tab_id, webview.entity_id())` pairs started for the active check.
    active_pages: Vec<(u64, gpui::EntityId)>,
    /// The pages not done yet.
    tabs: HashMap<u64, Step>,
    /// The user chose to stay on one of them.
    stayed: bool,
    /// Counts the checks, so a timer left from one does not act on the next.
    round: u64,
    /// Monotonic counter bumped by `stop_asking_pages_to_leave`, so a Quit
    /// waiting on a `Subset` check does not start stage 2 if cancelled during
    /// the handoff.
    cancel_epoch: u64,
    /// Pages asked by a check that ended before they answered. Their
    /// agreement may still come, and must not close their tab.
    late: HashSet<u64>,
    /// Who is waiting for the answer: `true` when the window may go.
    waiters: Vec<oneshot::Sender<bool>>,
}

/// What the end of a check leaves to do.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    may_go: bool,
    /// Pages still asked, whose own "Leave site?" should go if staying.
    still_asked: Vec<u64>,
}

impl Leaving {
    fn is_running(&self) -> bool {
        self.active
    }

    fn start(&mut self, pages: impl IntoIterator<Item = (u64, gpui::EntityId)>, scope: LeaveScope) {
        self.round += 1;
        self.active = true;
        self.scope = scope;
        self.stayed = false;
        self.active_pages = pages.into_iter().collect();
        self.tabs = self
            .active_pages
            .iter()
            .map(|(id, _)| (*id, Step::Probing))
            .collect();
    }

    fn already_asked_with(
        &self,
        exclude: &HashSet<(u64, gpui::EntityId)>,
    ) -> HashSet<(u64, gpui::EntityId)> {
        let mut already_asked = exclude.clone();
        already_asked.extend(self.active_pages.iter().copied());
        already_asked
    }

    fn is_asked(&self, id: u64) -> bool {
        self.tabs.get(&id) == Some(&Step::Asked)
    }

    /// The page said whether it has been used. Says whether to ask it now.
    fn probed(&mut self, id: u64, used: bool) -> bool {
        if self.tabs.get(&id) != Some(&Step::Probing) {
            return false;
        }
        if used {
            self.tabs.insert(id, Step::Asked);
        } else {
            self.tabs.remove(&id);
        }
        used
    }

    /// The pages that did not say in time, which are asked now.
    fn probe_timed_out(&mut self) -> Vec<u64> {
        let mut silent: Vec<u64> = self
            .tabs
            .iter_mut()
            .filter(|(_, step)| **step == Step::Probing)
            .map(|(id, step)| {
                *step = Step::Asked;
                *id
            })
            .collect();
        silent.sort_unstable();
        silent
    }

    /// The page agreed to go. Says whether that was an answer to this, and
    /// so not a reason to close its tab.
    fn agreed(&mut self, id: u64) -> bool {
        self.tabs.remove(&id).is_some() || self.late.remove(&id)
    }

    /// The user chose to stay on page `id`. Its page will not agree after
    /// all, so it is done.
    fn stay(&mut self, id: u64) {
        if self.tabs.remove(&id).is_some() {
            self.stayed = true;
        }
    }

    /// Page `id`'s "Leave site?" was taken away, which is staying: no
    /// agreement will come from it.
    fn withdrawn(&mut self, id: u64) {
        self.late.remove(&id);
    }

    /// Gives up the check as if the user had stayed.
    fn give_up(&mut self) {
        if self.is_running() {
            self.stayed = true;
        }
    }

    /// Ends the check once its answer is known.
    fn finish(&mut self) -> Option<Outcome> {
        if !self.active || (!self.stayed && !self.tabs.is_empty()) {
            return None;
        }
        let may_go = !self.stayed;
        self.active = false;
        self.scope = LeaveScope::default();
        self.active_pages.clear();
        self.stayed = false;
        let mut still_asked: Vec<u64> = self
            .tabs
            .drain()
            .filter(|(_, step)| *step == Step::Asked)
            .map(|(id, _)| id)
            .collect();
        still_asked.sort_unstable();
        self.late.extend(&still_asked);
        Some(Outcome {
            may_go,
            still_asked,
        })
    }
}

/// Outcome of starting a batch leave check (`clear_unpinned`, `delete_space`).
pub(super) enum BatchLeave {
    /// No loaded non-crashed pages needed checking.
    Immediate,
    /// Pages are being asked; `true` means all agreed or timed out without Stay.
    Wait(oneshot::Receiver<bool>),
    /// Another leave check (Quit, window close, or another batch) is already active.
    Busy,
}

impl BrowserWindow {
    fn start_leaving_for_pages(
        &mut self,
        pages: Vec<(u64, gpui::Entity<Webview>)>,
        scope: LeaveScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let leaving = &mut self.page_ui.requests.leaving;
        leaving.start(
            pages.iter().map(|(id, page)| (*id, page.entity_id())),
            scope,
        );
        let round = leaving.round;
        let question =
            gpui_cef::post_message_script(&format!("{ANSWER_PREFIX:?} + {HAS_BEEN_USED}"));
        for (_, page) in &pages {
            // Also wakes a frozen page, so it can answer what comes next.
            page.read(cx).eval(&question);
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PROBE_TIMEOUT).await;
            let asking = this.update(cx, |this, cx| this.leave_probe_timed_out(round, cx));
            if !matches!(asking, Ok(true)) {
                return;
            }
            loop {
                cx.background_executor()
                    .timer(super::page_requests::CLOSE_TIMEOUT)
                    .await;
                let asking = this.update(cx, |this, cx| this.leave_timed_out(round, cx));
                if !matches!(asking, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Asks a specific subset of pages whether they may be removed in a batch.
    /// Does not clobber or join an already-running check (returns `Busy`).
    pub(super) fn ask_batch_pages_to_leave(
        &mut self,
        pages: Vec<(u64, gpui::Entity<Webview>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> BatchLeave {
        if self.page_ui.requests.leaving.is_running() {
            return BatchLeave::Busy;
        }
        if pages.is_empty() {
            return BatchLeave::Immediate;
        }
        self.start_leaving_for_pages(pages, LeaveScope::Subset, window, cx);
        let (answer, waiting) = oneshot::channel();
        self.page_ui.requests.leaving.waiters.push(answer);
        BatchLeave::Wait(waiting)
    }

    fn window_leave_pages(
        &self,
        exclude: &HashSet<(u64, gpui::EntityId)>,
    ) -> Vec<(u64, gpui::Entity<Webview>)> {
        self.spaces
            .iter()
            .filter(|space| !space.is_agent_controlled())
            .flat_map(|space| space.favorites.iter().chain(&space.tabs))
            .filter(|tab| tab.crashed.is_none())
            .filter_map(|tab| {
                let webview = tab.webview.clone()?;
                let key = (tab.id, webview.entity_id());
                (!exclude.contains(&key)).then_some((tab.id, webview))
            })
            .collect()
    }

    /// Asks this window's pages whether it may go, for Quit or for closing
    /// it. `None` when there is no page to ask; otherwise the answer comes,
    /// `true` when the window may go. Asking again while a window check is
    /// under way waits for that one; if a `Subset` batch check is under way,
    /// waits for it and then asks the remaining window pages.
    pub(crate) fn ask_pages_to_leave(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<oneshot::Receiver<bool>> {
        self.ask_pages_to_leave_excluding(&HashSet::new(), window, cx)
    }

    fn ask_pages_to_leave_excluding(
        &mut self,
        exclude: &HashSet<(u64, gpui::EntityId)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<oneshot::Receiver<bool>> {
        if !self.page_ui.requests.leaving.is_running() {
            let pages = self.window_leave_pages(exclude);
            if pages.is_empty() {
                return None;
            }
            self.start_leaving_for_pages(pages, LeaveScope::Window, window, cx);
            let (answer, waiting) = oneshot::channel();
            self.page_ui.requests.leaving.waiters.push(answer);
            return Some(waiting);
        }

        if self.page_ui.requests.leaving.scope == LeaveScope::Window {
            let (answer, waiting) = oneshot::channel();
            self.page_ui.requests.leaving.waiters.push(answer);
            return Some(waiting);
        }

        let leaving = &mut self.page_ui.requests.leaving;
        let already_asked = leaving.already_asked_with(exclude);
        let cancel_epoch = leaving.cancel_epoch;
        let (sub_tx, sub_rx) = oneshot::channel();
        leaving.waiters.push(sub_tx);
        let (quit_tx, quit_rx) = oneshot::channel();
        cx.spawn_in(window, async move |this, cx| {
            if sub_rx.await != Ok(true) {
                quit_tx.send(false).ok();
                return;
            }
            let next = this.update_in(cx, |this, window, cx| {
                if this.page_ui.requests.leaving.cancel_epoch != cancel_epoch {
                    return None;
                }
                Some(this.ask_pages_to_leave_excluding(&already_asked, window, cx))
            });
            let may_go = match next {
                Ok(Some(Some(next_rx))) => next_rx.await == Ok(true),
                Ok(Some(None)) => true,
                Ok(None) | Err(_) => false,
            };
            quit_tx.send(may_go).ok();
        })
        .detach();
        Some(quit_rx)
    }

    /// Whether this window's pages are being asked whether it may go.
    pub(crate) fn is_asking_pages_to_leave(&self) -> bool {
        self.page_ui.requests.leaving.is_running()
    }

    /// Stops asking, as if the user had stayed: another window's page kept
    /// Quit from going through.
    pub(crate) fn stop_asking_pages_to_leave(&mut self, cx: &mut Context<Self>) {
        self.page_ui.requests.leaving.cancel_epoch += 1;
        self.page_ui.requests.leaving.give_up();
        self.settle_leaving(cx);
    }

    /// Whether page `id` is asked whether its window may go, so a "Leave
    /// site?" from it should come forward.
    pub(super) fn is_asked_to_leave(&self, id: u64) -> bool {
        self.page_ui.requests.leaving.is_asked(id)
    }

    /// A page answering whether it has been used.
    pub(super) fn on_leave_answer(&mut self, id: u64, message: &str, cx: &mut Context<Self>) {
        let Some(answer) = message.strip_prefix(ANSWER_PREFIX) else {
            return;
        };
        if self.page_ui.requests.leaving.probed(id, answer == "true") {
            self.ask_page_to_leave(id, cx);
        }
        self.settle_leaving(cx);
    }

    /// Page `id` agreed to go. Says whether that answers a check here, in
    /// which case its tab stays.
    pub(super) fn page_agreed_to_leave(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        if !self.page_ui.requests.leaving.agreed(id) {
            return false;
        }
        self.settle_leaving(cx);
        true
    }

    /// The user chose to stay on page `id`.
    pub(super) fn page_stayed(&mut self, id: u64, cx: &mut Context<Self>) {
        self.page_ui.requests.leaving.stay(id);
        self.settle_leaving(cx);
    }

    fn ask_page_to_leave(&self, id: u64, cx: &App) {
        if let Some(page) = self.page_of(id) {
            page.read(cx).close_gracefully();
        }
    }

    fn leave_probe_timed_out(&mut self, round: u64, cx: &mut Context<Self>) -> bool {
        let leaving = &mut self.page_ui.requests.leaving;
        if leaving.round != round || !leaving.is_running() {
            return false;
        }
        for id in leaving.probe_timed_out() {
            self.ask_page_to_leave(id, cx);
        }
        self.settle_leaving(cx);
        self.page_ui.requests.leaving.is_running()
    }

    /// Time is up for the pages asked. One asking the user waits for the
    /// user; the rest count as agreeing. Says whether to keep waiting.
    fn leave_timed_out(&mut self, round: u64, cx: &mut Context<Self>) -> bool {
        let leaving = &self.page_ui.requests.leaving;
        if leaving.round != round || !leaving.is_running() {
            return false;
        }
        let done: Vec<u64> = leaving
            .tabs
            .iter()
            .filter(|(_, step)| **step == Step::Asked)
            .map(|(id, _)| *id)
            .filter(|id| {
                !self
                    .page_of(*id)
                    .is_some_and(|page| page.read(cx).page_requests().iter().any(is_leave_prompt))
            })
            .collect();
        for id in done {
            self.page_ui.requests.leaving.agreed(id);
        }
        self.settle_leaving(cx);
        self.page_ui.requests.leaving.is_running()
    }

    /// Hands out the answer once there is one. Staying takes away the other
    /// pages' "Leave site?" too: the user has answered for all of them.
    fn settle_leaving(&mut self, cx: &mut Context<Self>) {
        let Some(outcome) = self.page_ui.requests.leaving.finish() else {
            return;
        };
        if !outcome.may_go {
            for id in &outcome.still_asked {
                let Some(page) = self.page_of(*id) else {
                    continue;
                };
                let page = page.read(cx);
                let prompts: Vec<u64> = page
                    .page_requests()
                    .iter()
                    .filter(|request| is_leave_prompt(request))
                    .map(|request| request.id())
                    .collect();
                if prompts.is_empty() {
                    continue;
                }
                for request in prompts {
                    page.answer_page_request(request, PageAnswer::Cancel);
                }
                self.page_ui.requests.leaving.withdrawn(*id);
            }
        }
        for waiter in self.page_ui.requests.leaving.waiters.drain(..) {
            waiter.send(outcome.may_go).ok();
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(id: u64) -> (u64, gpui::EntityId) {
        (id, gpui::EntityId::from(id + 1000))
    }

    fn pages<const N: usize>(ids: [u64; N]) -> [(u64, gpui::EntityId); N] {
        ids.map(page)
    }

    #[test]
    fn a_window_goes_once_every_page_agrees() {
        let mut leaving = Leaving::default();
        leaving.start(pages([1, 2, 3]), LeaveScope::Window);
        // 1 was never used: nothing to ask it.
        assert!(!leaving.probed(1, false));
        assert!(leaving.probed(2, true));
        assert_eq!(leaving.finish(), None);
        assert_eq!(leaving.probe_timed_out(), [3]);
        assert!(leaving.agreed(2));
        assert_eq!(leaving.finish(), None);
        assert!(leaving.agreed(3));
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: true,
                still_asked: vec![],
            })
        );
        assert!(!leaving.is_running());
    }

    #[test]
    fn staying_on_one_page_keeps_the_window_and_ends_the_check() {
        let mut leaving = Leaving::default();
        leaving.start(pages([1, 2, 3]), LeaveScope::Window);
        assert!(leaving.probed(1, true));
        assert!(leaving.probed(2, true));
        assert!(!leaving.probed(3, false));
        leaving.stay(1);
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: false,
                still_asked: vec![2],
            })
        );
        // Page 1 will not agree now, so its own close later is its own.
        assert!(!leaving.agreed(1));
        assert!(!leaving.is_running());
        // Page 2's late agreement answers the check that ended, and must not
        // close its tab; it is heard once.
        assert!(leaving.agreed(2));
        assert!(!leaving.agreed(2));
    }

    #[test]
    fn a_page_whose_prompt_was_taken_away_is_not_waited_for() {
        let mut leaving = Leaving::default();
        leaving.start(pages([1, 2]), LeaveScope::Window);
        assert!(leaving.probed(1, true));
        assert!(leaving.probed(2, true));
        leaving.stay(1);
        assert_eq!(leaving.finish().map(|o| o.still_asked), Some(vec![2]));
        leaving.withdrawn(2);
        // A close of tab 2 from now on is the user's own, and goes through.
        assert!(!leaving.agreed(2));
    }

    #[test]
    fn staying_on_a_page_outside_the_check_changes_nothing() {
        let mut leaving = Leaving::default();
        leaving.start(pages([1]), LeaveScope::Window);
        leaving.stay(9);
        assert_eq!(leaving.finish(), None);
        // Nor does a tab's own close, outside any check, count as an answer.
        assert!(!leaving.agreed(9));
    }

    #[test]
    fn a_late_probe_answer_is_ignored() {
        let mut leaving = Leaving::default();
        leaving.start(pages([1]), LeaveScope::Window);
        assert_eq!(leaving.probe_timed_out(), [1]);
        // Asked already, after the probe ran out of time.
        assert!(!leaving.probed(1, true));
        assert!(leaving.is_asked(1));
    }

    #[test]
    fn giving_up_counts_as_staying() {
        let mut leaving = Leaving::default();
        // With no check under way there is nothing to give up.
        leaving.give_up();
        assert_eq!(leaving.finish(), None);
        leaving.start(pages([1, 2]), LeaveScope::Window);
        leaving.give_up();
        assert_eq!(leaving.finish().map(|o| o.may_go), Some(false));
    }

    #[test]
    fn a_new_check_starts_a_new_round() {
        let mut leaving = Leaving::default();
        leaving.start(pages([1]), LeaveScope::Window);
        let first = leaving.round;
        leaving.give_up();
        leaving.finish();
        leaving.start(pages([1]), LeaveScope::Window);
        assert_ne!(leaving.round, first);
    }

    #[test]
    fn stay_cancels_batch_and_reports_remaining_asked_pages() {
        let mut leaving = Leaving::default();
        leaving.start(pages([10, 20]), LeaveScope::Subset);
        assert!(leaving.is_running());
        assert_eq!(leaving.scope, LeaveScope::Subset);
        assert!(leaving.probed(10, true));
        assert!(leaving.probed(20, true));
        leaving.stay(10);
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: false,
                still_asked: vec![20],
            })
        );
        assert!(!leaving.is_running());
        assert_eq!(leaving.scope, LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());
    }

    #[test]
    fn subset_scope_tracks_active_pages_and_extends_exclusions_by_tab_and_entity() {
        let mut leaving = Leaving::default();
        let tab_a = (1, gpui::EntityId::from(101));
        let tab_b = (2, gpui::EntityId::from(202));
        let tab_a_reloaded = (1, gpui::EntityId::from(199));

        leaving.start([tab_a], LeaveScope::Subset);
        assert_eq!(leaving.scope, LeaveScope::Subset);
        assert_eq!(leaving.active_pages, vec![tab_a]);

        let exclude = HashSet::from([tab_b]);
        let already_asked = leaving.already_asked_with(&exclude);
        assert!(already_asked.contains(&tab_a));
        assert!(already_asked.contains(&tab_b));
        // Same tab id with a different webview entity must still be checked.
        assert!(!already_asked.contains(&tab_a_reloaded));
    }

    #[test]
    fn scope_transitions_subset_to_window_and_resets_after_finish() {
        let mut leaving = Leaving::default();
        assert_eq!(leaving.scope, LeaveScope::Window);

        let tab_a = page(1);
        let tab_b = page(2);
        leaving.start([tab_a], LeaveScope::Subset);
        assert_eq!(leaving.scope, LeaveScope::Subset);
        let already_asked = leaving.already_asked_with(&HashSet::new());
        assert_eq!(already_asked, HashSet::from([tab_a]));

        assert!(leaving.probed(tab_a.0, true));
        assert!(leaving.agreed(tab_a.0));
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: true,
                still_asked: vec![],
            })
        );
        assert_eq!(leaving.scope, LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());

        leaving.start([tab_b], LeaveScope::Window);
        assert_eq!(leaving.scope, LeaveScope::Window);
        assert_eq!(leaving.active_pages, vec![tab_b]);
        assert!(leaving.probed(tab_b.0, true));
        leaving.stay(tab_b.0);
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: false,
                still_asked: vec![],
            })
        );
        assert_eq!(leaving.scope, LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());
    }

    #[test]
    fn default_scope_is_window_and_give_up_cancels_subset() {
        let mut leaving = Leaving::default();
        assert_eq!(leaving.scope, LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());

        leaving.start(pages([1, 2]), LeaveScope::Subset);
        assert_eq!(leaving.scope, LeaveScope::Subset);
        assert!(leaving.probed(1, true));
        leaving.give_up();
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: false,
                still_asked: vec![1],
            })
        );
        assert!(!leaving.is_running());
        assert_eq!(leaving.scope, LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());
    }
}
