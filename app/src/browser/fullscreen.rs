//! A page taking the whole window, as a video does: the sidebar and the
//! page's margins go, and the window goes fullscreen unless it already is.
//! Nothing is changed that has to be put back: the sidebar's own state stays
//! as it was, and simply does not count while this lasts.
//!
//! With the sidebar and the address gone, a page could draw a browser of its
//! own, address and all. So each time a page goes fullscreen a card says for
//! a few seconds whose page it is, and how to leave.

use std::time::Instant;

use gpui::{prelude::*, AnyElement, Context, Task, Window};
use orbit_browser_core::fullscreen::{whose, LeaveAction, WindowFullscreen, NOTICE_FOR, WATCH};

use super::{notice, BrowserWindow};
use crate::i18n::{t, tf};

pub(super) struct PageFullscreen {
    tab: u64,
    window: WindowFullscreen,
    since: Instant,
    /// Who the page is, while the card saying so is up.
    notice: Option<String>,
    _watch: Task<()>,
    _notice_timer: Task<()>,
}

impl BrowserWindow {
    pub(super) fn is_page_fullscreen(&self) -> bool {
        self.links.fullscreen.is_some()
    }

    pub(super) fn on_page_fullscreen(
        &mut self,
        tab_id: u64,
        fullscreen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let holder = self.links.fullscreen.as_ref().map(|state| state.tab);
        if !fullscreen {
            if holder == Some(tab_id) {
                self.leave_page_fullscreen(window, cx);
            }
            return;
        }
        if let Some(current_holder) = holder {
            if current_holder != tab_id {
                self.exit_page_fullscreen(tab_id, cx);
            }
            return;
        }
        // Only the page showing can have the window.
        if self.active != Some(tab_id) {
            self.exit_page_fullscreen(tab_id, cx);
            return;
        }
        let already = window.is_fullscreen();
        if !already {
            window.toggle_fullscreen();
        }
        let url = self
            .tab_webview(tab_id)
            .map(|webview| webview.read(cx).url())
            .unwrap_or_default();
        self.links.fullscreen = Some(PageFullscreen {
            tab: tab_id,
            window: WindowFullscreen::new(already),
            since: Instant::now(),
            notice: Some(whose(&url)),
            _notice_timer: cx.spawn(async move |this, cx| {
                cx.background_executor().timer(NOTICE_FOR).await;
                this.update(cx, |this, cx| {
                    if let Some(state) = this.links.fullscreen.as_mut() {
                        state.notice = None;
                        cx.notify();
                    }
                })
                .ok();
            }),
            _watch: cx.spawn_in(window, async move |this, cx| loop {
                cx.background_executor().timer(WATCH).await;
                let watching = this.update_in(cx, |this, window, cx| {
                    this.watch_window_fullscreen(window, cx)
                });
                if watching.is_err() {
                    break;
                }
            }),
        });
        cx.notify();
    }

    /// The card that names a page that has just gone fullscreen.
    pub(super) fn render_fullscreen_notice(&self) -> Option<AnyElement> {
        let who = self.links.fullscreen.as_ref()?.notice.as_ref()?;
        Some(
            notice::card(
                "fullscreen-notice",
                "world",
                notice::text(
                    tf(
                        || format!("{who} 已进入全屏"),
                        || format!("{who} is full screen"),
                    ),
                    Some(t("按 Esc 退出", "Press Esc to exit").into()),
                ),
                Vec::new(),
            )
            .into_any_element(),
        )
    }

    /// The window left fullscreen by some other way, like its green button,
    /// or never entered native fullscreen before `ENTER_TIMEOUT`: the page
    /// goes with it.
    fn watch_window_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fullscreen = window.is_fullscreen();
        let Some(state) = self.links.fullscreen.as_mut() else {
            return;
        };
        if state
            .window
            .left_or_timed_out(fullscreen, state.since.elapsed())
        {
            let tab = state.tab;
            self.links.fullscreen = None;
            self.exit_page_fullscreen(tab, cx);
            cx.notify();
        }
    }

    /// Everything back as it was, the window included. The sidebar's state
    /// was never touched, so it only has to count again.
    fn leave_page_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.links.fullscreen.take() else {
            return;
        };
        match state
            .window
            .leave_action(window.is_fullscreen(), state.since.elapsed())
        {
            LeaveAction::None => {}
            LeaveAction::ToggleNow => window.toggle_fullscreen(),
            LeaveAction::ToggleAfter(wait) => cx
                .spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    this.update_in(cx, |this, window, _| {
                        if !this.is_page_fullscreen() && window.is_fullscreen() {
                            window.toggle_fullscreen();
                        }
                    })
                    .ok();
                })
                .detach(),
        }
        cx.notify();
    }

    fn exit_page_fullscreen(&self, tab_id: u64, cx: &mut Context<Self>) {
        let page = self.all_tabs().find(|tab| tab.id == tab_id);
        if let Some(webview) = page.and_then(|tab| tab.webview.as_ref()) {
            webview.read(cx).exit_fullscreen();
        }
    }

    /// A fullscreen page that is no longer showing, because another tab was
    /// picked or it was closed, gives the window back. Runs on every render
    /// of the window.
    pub(super) fn sync_page_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.links.fullscreen.as_ref().map(|state| state.tab) else {
            return;
        };
        if self.active == Some(tab) {
            return;
        }
        // Not from inside rendering: CEF may run the message loop.
        cx.defer_in(window, move |this, window, cx| {
            let still_stale = this
                .links
                .fullscreen
                .as_ref()
                .is_some_and(|state| state.tab == tab)
                && this.active != Some(tab);
            if !still_stale {
                return;
            }
            this.exit_page_fullscreen(tab, cx);
            this.leave_page_fullscreen(window, cx);
        });
    }
}
