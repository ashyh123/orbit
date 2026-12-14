//! Unread counts that web apps put in their titles, like "(3) Inbox",
//! "Inbox (3) - Gmail" or "Slack | 5 new". Pinned tabs and favorites show
//! the count as a badge, as Arc does, while their page is loaded.

use gpui::{div, prelude::*, px, rgba, AnyElement, App, SharedString};
pub(super) use orbit_browser_core::unread::{badge_text, unread_count};

use super::{BrowserWindow, Tab};
use crate::style::colors;

impl BrowserWindow {
    /// The unread count on a pinned tab or favorite. It comes from the page's
    /// own title, so a renamed tab still shows it.
    pub(super) fn render_unread_badge(&self, tab: &Tab, cx: &App) -> Option<AnyElement> {
        // A sleeping tab's title is the one it had when it went to sleep, so
        // its count would be out of date.
        if !tab.pinned || tab.webview.is_none() {
            return None;
        }
        let count = unread_count(&tab.title(cx))?;
        Some(
            div()
                .flex_shrink_0()
                .min_w(px(16.))
                .h(px(16.))
                .px(px(4.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(colors().accent))
                .text_color(rgba(colors().on_accent))
                .text_size(px(10.))
                .child(SharedString::from(badge_text(count)))
                .into_any_element(),
        )
    }
}
