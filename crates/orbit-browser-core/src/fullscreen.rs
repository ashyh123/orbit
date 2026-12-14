//! Pure fullscreen state tracking and site-notice formatting.

use std::time::Duration;

use orbit_core::{i18n::t, url::display_host};

/// How often to look at whether the window is still fullscreen. gpui has no
/// event for it, and it is not settled at the last resize it sees.
pub const WATCH: Duration = Duration::from_millis(250);
/// How long macOS takes to go fullscreen. It ignores a toggle until then.
pub const WINDOW_TRANSITION: Duration = Duration::from_secs(1);
/// How long to wait for macOS to enter native fullscreen before giving up.
pub const ENTER_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the card naming the page stays up.
pub const NOTICE_FOR: Duration = Duration::from_secs(4);

/// Who a page at `url` is, as the card names it: its host, as the address
/// shows it, or what it is if it has none.
pub fn whose(url: &str) -> String {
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
pub struct WindowFullscreen {
    /// It was fullscreen before the page was, and stays so after.
    pub already: bool,
    /// It has been seen fullscreen since.
    pub reached: bool,
}

/// What to do with the native window when a page leaves fullscreen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveAction {
    None,
    ToggleNow,
    ToggleAfter(Duration),
}

impl WindowFullscreen {
    pub fn new(already: bool) -> Self {
        Self {
            already,
            reached: already,
        }
    }

    /// Takes in whether the window is fullscreen now, and says whether that
    /// means it has left, which the page has to follow. Until it has got
    /// there it cannot have left: it may not have started.
    pub fn left(&mut self, fullscreen: bool) -> bool {
        let left = self.reached && !fullscreen;
        self.reached |= fullscreen;
        left
    }

    /// Takes in whether the window is fullscreen now and how long ago the page
    /// asked for it, and says whether the page should exit fullscreen: either
    /// because the window left native fullscreen after reaching it, or because
    /// the window never entered native fullscreen before [`ENTER_TIMEOUT`].
    pub fn left_or_timed_out(&mut self, fullscreen: bool, elapsed: Duration) -> bool {
        if self.left(fullscreen) {
            return true;
        }
        !self.reached && !fullscreen && elapsed >= ENTER_TIMEOUT
    }

    /// Whether the window is fullscreen because of the page alone.
    pub fn owed_back(&self, fullscreen: bool) -> bool {
        !self.already && fullscreen
    }

    /// What to do with the native window when the page leaves fullscreen after
    /// `elapsed`: while inside macOS's enter-fullscreen transition window,
    /// always wait for the transition to settle regardless of `fullscreen`,
    /// because `window.is_fullscreen()` can still report `false` mid-animation.
    pub fn leave_action(&self, fullscreen: bool, elapsed: Duration) -> LeaveAction {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_names_the_site_as_the_address_does() {
        orbit_core::i18n::with_language(orbit_core::i18n::UiLanguage::En, || {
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
        orbit_core::i18n::with_language(orbit_core::i18n::UiLanguage::ZhCn, || {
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
