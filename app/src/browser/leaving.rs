//! Asking a window's pages before the window goes: on Quit and on closing the
//! window, each page that may have something to say gets its `beforeunload`.

use std::collections::HashMap;

use futures::channel::oneshot;
use gpui::{App, Context, Entity, EntityId, Window};
use gpui_cef::{PageAnswer, Webview};
use orbit_browser_core::leaving::{
    LeaveScope, LeavingState, ANSWER_PREFIX, HAS_BEEN_USED, PROBE_TIMEOUT,
};

use super::{page_requests::is_leave_prompt, BrowserWindow, Tab};

type PageVersion = (EntityId, u64);

/// A check belongs to one close operation. Reuse answers only while the
/// tab, live webview and edits all still match, even across other windows.
#[derive(Default)]
pub(crate) struct LeaveChecks {
    asked: HashMap<(u64, EntityId), u64>,
}

#[derive(Debug, Eq, PartialEq)]
enum LeaveAction {
    Probe,
    ConfirmEdit,
}

pub(super) struct LeavePage {
    id: u64,
    version: PageVersion,
    page: Entity<Webview>,
    action: LeaveAction,
}

impl LeaveChecks {
    fn remember(&mut self, pages: &[(u64, PageVersion)]) {
        for &(id, (entity, epoch)) in pages {
            self.asked.insert((id, entity), epoch);
        }
    }

    fn action(&self, id: u64, (entity, epoch): PageVersion) -> Option<LeaveAction> {
        match self.asked.get(&(id, entity)) {
            None => Some(LeaveAction::Probe),
            Some(previous) if *previous != epoch => Some(LeaveAction::ConfirmEdit),
            Some(_) => None,
        }
    }

    pub(super) fn pending<'a>(&self, tabs: impl Iterator<Item = &'a Tab>) -> Vec<LeavePage> {
        tabs.filter(|tab| tab.crashed.is_none())
            .filter_map(|tab| {
                let page = tab.webview.as_ref()?;
                let version = (page.entity_id(), tab.edit_epoch);
                Some(LeavePage {
                    id: tab.id,
                    version,
                    action: self.action(tab.id, version)?,
                    page: page.clone(),
                })
            })
            .collect()
    }
}

/// One window's pages being asked whether the window may go.
#[derive(Default)]
pub(super) struct Leaving {
    state: LeavingState<PageVersion>,
    /// Who is waiting for the answer: `true` when the window may go.
    waiters: Vec<oneshot::Sender<bool>>,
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
        pages: Vec<LeavePage>,
        scope: LeaveScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let leaving = &mut self.page_ui.requests.leaving;
        leaving
            .state
            .start(pages.iter().map(|p| (p.id, p.version)), scope);
        let round = leaving.state.round();
        let question =
            gpui_cef::post_message_script(&format!("{ANSWER_PREFIX:?} + {HAS_BEEN_USED}"));
        for target in &pages {
            let page = target.page.read(cx);
            // A draft can also be in an embedded frame. Arm one notification
            // per frame before probing so a later edit invalidates this pass.
            page.eval_in_all_frames("window.dispatchEvent(new Event('orbit-watch-edits'))");
            if target.action == LeaveAction::ConfirmEdit {
                // CEF can acknowledge a second close without firing beforeunload
                // again. Never apply that earlier consent to a newer edit.
                leaving.state.probed(target.id, true);
                page.confirm_close_after_edit();
            } else {
                page.eval(&question);
            }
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

    /// The caller rechecks its current targets after a positive reply. Waiters
    /// on a subset inherit only the versions that subset actually checked.
    fn wait_for_leave(&mut self, checks: &mut LeaveChecks) -> oneshot::Receiver<bool> {
        let leaving = &mut self.page_ui.requests.leaving;
        checks.remember(leaving.state.active_pages());
        let (answer, waiting) = oneshot::channel();
        leaving.waiters.push(answer);
        waiting
    }

    pub(super) fn ask_batch_pages_to_leave(
        &mut self,
        pages: Vec<LeavePage>,
        checks: &mut LeaveChecks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> BatchLeave {
        if pages.is_empty() {
            return BatchLeave::Immediate;
        }
        if self.is_asking_pages_to_leave() {
            return BatchLeave::Busy;
        }
        self.start_leaving_for_pages(pages, LeaveScope::Subset, window, cx);
        BatchLeave::Wait(self.wait_for_leave(checks))
    }

    /// None means the caller can close the window in this same update.
    pub(crate) fn ask_pages_to_leave(
        &mut self,
        checks: &mut LeaveChecks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<oneshot::Receiver<bool>> {
        if !self.is_asking_pages_to_leave() {
            let tabs = self
                .spaces
                .iter()
                .filter(|space| !space.is_agent_controlled())
                .flat_map(|space| space.favorites.iter().chain(&space.tabs));
            let pages = checks.pending(tabs);
            if pages.is_empty() {
                return None;
            }
            self.start_leaving_for_pages(pages, LeaveScope::Window, window, cx);
        }
        Some(self.wait_for_leave(checks))
    }

    /// Whether this window's pages are being asked whether it may go.
    pub(crate) fn is_asking_pages_to_leave(&self) -> bool {
        self.page_ui.requests.leaving.state.is_running()
    }

    /// Stops asking, as if the user had stayed: another window's page kept
    /// Quit from going through.
    pub(crate) fn stop_asking_pages_to_leave(&mut self, cx: &mut Context<Self>) {
        self.page_ui.requests.leaving.state.give_up();
        self.settle_leaving(cx);
    }

    /// Whether page `id` is asked whether its window may go, so a "Leave
    /// site?" from it should come forward.
    pub(super) fn is_asked_to_leave(&self, id: u64) -> bool {
        self.page_ui.requests.leaving.state.is_asked(id)
    }

    /// A page answering whether it has been used.
    pub(super) fn on_leave_answer(&mut self, id: u64, message: &str, cx: &mut Context<Self>) {
        let Some(answer) = message.strip_prefix(ANSWER_PREFIX) else {
            return;
        };
        if self
            .page_ui
            .requests
            .leaving
            .state
            .probed(id, answer == "true")
        {
            self.ask_page_to_leave(id, cx);
        }
        self.settle_leaving(cx);
    }

    /// Page `id` agreed to go. Says whether that answers a check here, in
    /// which case its tab stays.
    pub(super) fn page_agreed_to_leave(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        if !self.page_ui.requests.leaving.state.agreed(id) {
            return false;
        }
        self.settle_leaving(cx);
        true
    }

    /// The user chose to stay on page `id`.
    pub(super) fn page_stayed(&mut self, id: u64, cx: &mut Context<Self>) {
        self.page_ui.requests.leaving.state.stay(id);
        self.settle_leaving(cx);
    }

    fn ask_page_to_leave(&self, id: u64, cx: &App) {
        if let Some(page) = self.page_of(id) {
            page.read(cx).close_gracefully();
        }
    }

    fn leave_probe_timed_out(&mut self, round: u64, cx: &mut Context<Self>) -> bool {
        let leaving = &mut self.page_ui.requests.leaving;
        if leaving.state.round() != round || !leaving.state.is_running() {
            return false;
        }
        for id in leaving.state.probe_timed_out() {
            self.ask_page_to_leave(id, cx);
        }
        self.settle_leaving(cx);
        self.page_ui.requests.leaving.state.is_running()
    }

    /// Time is up for the pages asked. One asking the user waits for the
    /// user; the rest count as agreeing. Says whether to keep waiting.
    fn leave_timed_out(&mut self, round: u64, cx: &mut Context<Self>) -> bool {
        let leaving = &self.page_ui.requests.leaving;
        if leaving.state.round() != round || !leaving.state.is_running() {
            return false;
        }
        let done: Vec<u64> = leaving
            .state
            .asked_ids()
            .into_iter()
            .filter(|id| {
                !self
                    .page_of(*id)
                    .is_some_and(|page| page.read(cx).page_requests().iter().any(is_leave_prompt))
            })
            .collect();
        for id in done {
            self.page_ui.requests.leaving.state.agreed(id);
        }
        self.settle_leaving(cx);
        self.page_ui.requests.leaving.state.is_running()
    }

    /// Hands out the answer once there is one. Staying takes away the other
    /// pages' "Leave site?" too: the user has answered for all of them.
    fn settle_leaving(&mut self, cx: &mut Context<Self>) {
        let Some(outcome) = self.page_ui.requests.leaving.state.finish() else {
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
                self.page_ui.requests.leaving.state.withdrawn(*id);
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

    #[test]
    fn recheck_new_loaded_and_edited_pages_without_repeating_unchanged_prompts() {
        let mut leaving = LeavingState::default();
        let mut checks = LeaveChecks::default();
        let a = (EntityId::from(100), 1);
        let b = (EntityId::from(200), 0);
        leaving.start([(1, a), (2, b)], LeaveScope::Subset);
        assert!(!leaving.probed(2, false));
        assert!(leaving.probed(1, true));
        // Quit joins an in-progress batch after B's initial probe.
        checks.remember(leaving.active_pages());
        assert!(leaving.agreed(1));
        assert!(leaving.finish().unwrap().may_go);
        assert_eq!(checks.action(1, a), None);
        assert_eq!(checks.action(2, b), None);
        let edited = (b.0, 1);
        assert_eq!(checks.action(2, edited), Some(LeaveAction::ConfirmEdit));
        assert_eq!(
            checks.action(2, (EntityId::from(201), 0)),
            Some(LeaveAction::Probe)
        );
        assert_eq!(
            checks.action(3, (EntityId::from(300), 0)),
            Some(LeaveAction::Probe)
        );

        checks.remember(&[(2, edited)]);
        assert_eq!(checks.action(2, edited), None);
        assert_eq!(checks.action(2, (b.0, 2)), Some(LeaveAction::ConfirmEdit));
    }
}
