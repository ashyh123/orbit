//! A page taking the whole window, as a video does: the sidebar and the
//! page's margins go, and the window goes fullscreen unless it already is.
//! Nothing is changed that has to be put back: the sidebar's own state stays
//! as it was, and simply does not count while this lasts.
//!
//! With the sidebar and the address gone, a page could draw a browser of its
//! own, address and all. So each time a page goes fullscreen a card says for
//! a few seconds whose page it is, and how to leave.

use std::time::{Duration, Instant};

use gpui::{prelude::*, AnyElement, Context, Task, Window};

use super::{notice, BrowserWindow};
use crate::{
    i18n::{t, tf},
    url::display_host,
};

/// How often to look at whether the window is still fullscreen. gpui has no
/// event for it, and it is not settled at the last resize it sees.
const WATCH: Duration = Duration::from_millis(250);
/// How long macOS takes to go fullscreen. It ignores a toggle until then.
const WINDOW_TRANSITION: Duration = Duration::from_secs(1);
/// How long to wait for macOS to enter native fullscreen before giving up.
const ENTER_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the card naming the page stays up.
const NOTICE_FOR: Duration = Duration::from_secs(4);

pub(super) struct PageFullscreen {
    tab: u64,
    window: WindowFullscreen,
    since: Instant,
    /// Who the page is, while the card saying so is up.
    notice: Option<String>,
    _watch: Task<()>,
    _notice_timer: Task<()>,
}

/// Who a page at `url` is, as the card names it: its host, as the address
/// shows it, or what it is if it has none.
fn whose(url: &str) -> String {
    let url = url.strip_prefix("blob:").unwrap_or(url);
    let scheme = url
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    let host = match scheme.as_deref() {
        Some("http" | "https") => display_host(url),
        _ => String::new(),
    };
    match scheme.as_deref() {
        _ if !host.is_empty() => host,
        Some("file") => t("此 Mac 上的文件", "A file on this Mac").into(),
        _ => t("此页面", "This page").into(),
    }
}

/// How the window has gone along with a page going fullscreen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowFullscreen {
    /// It was fullscreen before the page was, and stays so after.
    already: bool,
    /// It has been seen fullscreen since.
    reached: bool,
}

/// What to do with the native window when a page leaves fullscreen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeaveAction {
    None,
    ToggleNow,
    ToggleAfter(Duration),
}

impl WindowFullscreen {
    fn new(already: bool) -> Self {
        Self {
            already,
            reached: already,
        }
    }

    /// Takes in whether the window is fullscreen now, and says whether that
    /// means it has left, which the page has to follow. Until it has got
    /// there it cannot have left: it may not have started.
    fn left(&mut self, fullscreen: bool) -> bool {
        let left = self.reached && !fullscreen;
        self.reached |= fullscreen;
        left
    }

    /// Takes in whether the window is fullscreen now and how long ago the page
    /// asked for it, and says whether the page should exit fullscreen: either
    /// because the window left native fullscreen after reaching it, or because
    /// the window never entered native fullscreen before [`ENTER_TIMEOUT`].
    fn left_or_timed_out(&mut self, fullscreen: bool, elapsed: Duration) -> bool {
        if self.left(fullscreen) {
            return true;
        }
        !self.reached && !fullscreen && elapsed >= ENTER_TIMEOUT
    }

    /// Whether the window is fullscreen because of the page alone.
    fn owed_back(&self, fullscreen: bool) -> bool {
        !self.already && fullscreen
    }

    /// What to do with the native window when the page leaves fullscreen after
    /// `elapsed`: while inside macOS's enter-fullscreen transition window,
    /// always wait for the transition to settle regardless of `fullscreen`,
    /// because `window.is_fullscreen()` can still report `false` mid-animation.
    fn leave_action(&self, fullscreen: bool, elapsed: Duration) -> LeaveAction {
        if self.already {
            return LeaveAction::None;
        }
        if let Some(wait) = WINDOW_TRANSITION.checked_sub(elapsed) {
            return LeaveAction::ToggleAfter(wait);
        }
        if self.owed_back(fullscreen) {
            LeaveAction::ToggleNow
        } else {
            LeaveAction::None
        }
    }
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
    /// or never entered native fullscreen before [`ENTER_TIMEOUT`]: the page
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_names_the_site_as_the_address_does() {
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(whose("https://www.youtube.com/watch?v=1"), "youtube.com");
            assert_eq!(
                whose("https://accounts.google.com.evil.tld/login"),
                "accounts.google.com.evil.tld"
            );
            assert_eq!(whose("https://bank.com@evil.tld/"), "evil.tld");
            assert_eq!(whose("blob:https://evil.tld/1234"), "evil.tld");
            assert_eq!(whose("file:///Users/a/movie.html"), "A file on this Mac");
            assert_eq!(whose("about:blank"), "This page");
            assert_eq!(whose("data:text/html,<h1>Hi"), "This page");
            assert_eq!(whose(""), "This page");
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            assert_eq!(whose("file:///Users/a/movie.html"), "此 Mac 上的文件");
            assert_eq!(whose("about:blank"), "此页面");
        });
    }

    #[test]
    fn a_window_on_its_way_to_fullscreen_has_not_left_it() {
        let mut window = WindowFullscreen::new(false);
        assert!(!window.left(false));
        assert!(!window.left(false));
        assert!(!window.left(true));
    }

    #[test]
    fn leaving_macos_fullscreen_ends_the_page_fullscreen() {
        let mut window = WindowFullscreen::new(false);
        window.left(true);
        assert!(!window.left(true));
        assert!(window.left(false));
    }

    #[test]
    fn a_window_that_was_fullscreen_before_can_leave_too() {
        let mut window = WindowFullscreen::new(true);
        assert!(!window.left(true));
        assert!(window.left(false));
    }

    #[test]
    fn a_window_stays_as_it_was_found() {
        assert!(WindowFullscreen::new(false).owed_back(true));
        assert!(!WindowFullscreen::new(true).owed_back(true));
        // Already out, by some other way.
        assert!(!WindowFullscreen::new(false).owed_back(false));
    }

    #[test]
    fn page_fullscreen_times_out_when_native_fullscreen_is_never_reached() {
        let mut window = WindowFullscreen::new(false);
        assert!(!window.left_or_timed_out(false, Duration::ZERO));
        assert!(!window.left_or_timed_out(false, Duration::from_millis(250)));
        assert!(!window.left_or_timed_out(false, ENTER_TIMEOUT - Duration::from_millis(1)));
        assert!(window.left_or_timed_out(false, ENTER_TIMEOUT));
        assert!(window.left_or_timed_out(false, ENTER_TIMEOUT + Duration::from_secs(1)));
    }

    #[test]
    fn page_fullscreen_does_not_time_out_once_native_fullscreen_is_reached() {
        let mut window = WindowFullscreen::new(false);
        assert!(!window.left_or_timed_out(true, Duration::from_millis(500)));
        assert!(!window.left_or_timed_out(true, ENTER_TIMEOUT + Duration::from_secs(10)));
        assert!(window.left_or_timed_out(false, ENTER_TIMEOUT + Duration::from_secs(11)));

        let mut at_deadline = WindowFullscreen::new(false);
        assert!(!at_deadline.left_or_timed_out(true, ENTER_TIMEOUT));
        assert!(!at_deadline.left_or_timed_out(true, ENTER_TIMEOUT + Duration::from_secs(1)));
    }

    #[test]
    fn leaving_during_enter_transition_schedules_timer_even_before_native_fullscreen() {
        let entered = WindowFullscreen::new(false);
        let early = Duration::from_millis(200);
        let expected_wait = WINDOW_TRANSITION - early;
        assert_eq!(
            entered.leave_action(false, early),
            LeaveAction::ToggleAfter(expected_wait)
        );
        assert_eq!(
            entered.leave_action(true, early),
            LeaveAction::ToggleAfter(expected_wait)
        );
        assert_eq!(
            entered.leave_action(true, WINDOW_TRANSITION + Duration::from_millis(1)),
            LeaveAction::ToggleNow
        );
        assert_eq!(
            entered.leave_action(false, WINDOW_TRANSITION + Duration::from_millis(1)),
            LeaveAction::None
        );

        let already = WindowFullscreen::new(true);
        assert_eq!(already.leave_action(false, early), LeaveAction::None);
        assert_eq!(
            already.leave_action(true, WINDOW_TRANSITION + Duration::from_millis(1)),
            LeaveAction::None
        );
    }
}
