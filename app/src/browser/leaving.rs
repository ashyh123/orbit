//! Asking a window's pages before the window goes: on Quit and on closing the
//! window, each page that may have something to say gets its `beforeunload`.

use std::collections::HashSet;

use futures::channel::oneshot;
use gpui::{App, Context, Window};
use gpui_cef::{PageAnswer, Webview};
use orbit_browser_core::leaving::{
    LeaveScope, LeavingState, ANSWER_PREFIX, HAS_BEEN_USED, PROBE_TIMEOUT,
};

use super::{page_requests::is_leave_prompt, BrowserWindow};

/// One window's pages being asked whether the window may go.
#[derive(Default)]
pub(super) struct Leaving {
    state: LeavingState<gpui::EntityId>,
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
        pages: Vec<(u64, gpui::Entity<Webview>)>,
        scope: LeaveScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let leaving = &mut self.page_ui.requests.leaving;
        leaving.state.start(
            pages.iter().map(|(id, page)| (*id, page.entity_id())),
            scope,
        );
        let round = leaving.state.round();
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
        if self.page_ui.requests.leaving.state.is_running() {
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
    /// `true` when the window may go.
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
        if !self.page_ui.requests.leaving.state.is_running() {
            let pages = self.window_leave_pages(exclude);
            if pages.is_empty() {
                return None;
            }
            self.start_leaving_for_pages(pages, LeaveScope::Window, window, cx);
            let (answer, waiting) = oneshot::channel();
            self.page_ui.requests.leaving.waiters.push(answer);
            return Some(waiting);
        }

        if self.page_ui.requests.leaving.state.scope() == LeaveScope::Window {
            let (answer, waiting) = oneshot::channel();
            self.page_ui.requests.leaving.waiters.push(answer);
            return Some(waiting);
        }

        let leaving = &mut self.page_ui.requests.leaving;
        let already_asked = leaving.state.already_asked_with(exclude);
        let cancel_epoch = leaving.state.cancel_epoch();
        let (sub_tx, sub_rx) = oneshot::channel();
        leaving.waiters.push(sub_tx);
        let (quit_tx, quit_rx) = oneshot::channel();
        cx.spawn_in(window, async move |this, cx| {
            if sub_rx.await != Ok(true) {
                quit_tx.send(false).ok();
                return;
            }
            let next = this.update_in(cx, |this, window, cx| {
                if this.page_ui.requests.leaving.state.cancel_epoch() != cancel_epoch {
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
        self.page_ui.requests.leaving.state.is_running()
    }

    /// Stops asking, as if the user had stayed: another window's page kept
    /// Quit from going through.
    pub(crate) fn stop_asking_pages_to_leave(&mut self, cx: &mut Context<Self>) {
        self.page_ui.requests.leaving.state.bump_cancel_epoch();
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
