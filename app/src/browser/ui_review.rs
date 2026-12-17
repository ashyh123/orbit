//! Read-only observations for Pilot's gated browser surface.

use gpui::App;
use gpui_cef::{Engine, FindUpdate, Webview};
use serde_json::{json, Value};

use super::BrowserWindow;

impl BrowserWindow {
    pub(crate) fn review_visible_state(&self, cx: &App) -> Value {
        let mut state = self.verify_visible_state(cx);
        state["window_kind"] = json!(if self.is_private() {
            "private"
        } else {
            "browser"
        });
        // Keep the same order and slots as `panes`. An overview hides the pages.
        let urls = self.visible_pane_ids().into_iter().map(|id| {
            if self.spaces_overview {
                return None;
            }
            let tab = self.tabs_in_view().find(|tab| tab.id == id)?;
            pane_url(&tab.url(cx))
        });
        state["pane_urls"] = json!(urls.collect::<Vec<_>>());

        let page = self
            .active_tab()
            .filter(|tab| !self.spaces_overview && tab.crashed.is_none())
            .and_then(|tab| tab.webview.as_ref())
            .map(|view| view.read(cx));
        state["page_loading"] = json!(page.map(Webview::is_loading));
        state["can_go_back"] = json!(page.map(Webview::can_go_back));
        state["can_go_forward"] = json!(page.map(Webview::can_go_forward));
        state["page_mode"] = json!(page.map(|view| match view.engine() {
            Engine::WebKit => "webkit",
            Engine::Chromium if view.is_windowed() => "native",
            Engine::Chromium => "osr",
        }));
        state["page_bounds"] = json!(page.and_then(|view| {
            let bounds = view.bounds();
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            (width > 0. && height > 0.).then_some([
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                width,
                height,
            ])
        }));
        state["page_scroll_offset"] = json!(page.and_then(Webview::scroll_offset));

        let update = self.find.as_ref().and_then(|bar| {
            let query = bar.input.read(cx).committed_text()?;
            if query.is_empty() || query != bar.searched {
                return None;
            }
            page?.find_update()
        });
        state["find_open"] = json!(self.find.is_some());
        add_find_update(&mut state, update);
        state
    }
}

// CEF reports these at find time. Neither a count nor a rectangle guarantees
// a visible highlight in the current frame.
fn add_find_update(state: &mut Value, update: Option<FindUpdate>) {
    state["find_count"] = json!(update.map(|u| u.result.count));
    state["find_active"] = json!(update.map(|u| u.result.active));
    state["find_finished"] = json!(update.map(|u| u.result.finished));
    state["find_selection_rect"] = json!(update.and_then(|u| u.selection_rect));
}

// Additional pane addresses omit user info, query strings, fragments, and
// opaque URLs such as data: that can contain an entire document.
fn pane_url(url: &str) -> Option<String> {
    let address = crate::extensions::display_url(url);
    let address = address.split(['?', '#']).next()?;
    if address == "about:blank" {
        return Some(address.to_owned());
    }
    let (scheme, _) = address.split_once("://")?;
    if !matches!(scheme, "http" | "https" | "orbit" | crate::brand::SCHEME) {
        return None;
    }
    let host = crate::url::host_range(address)?;
    Some(format!("{scheme}://{}", &address[host.start..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_addresses_distinguish_paths_without_exposing_secrets_or_embedded_pages() {
        assert_eq!(
            pane_url("https://name:secret@example.org:8443/a/b?q=search#auth").as_deref(),
            Some("https://example.org:8443/a/b")
        );
        assert_eq!(
            pane_url("orbit://newtab").as_deref(),
            Some("orbit://newtab")
        );
        assert_eq!(pane_url("data:text/html,https://example.org/x"), None);
        assert_eq!(pane_url("file:///Users/name/private.html"), None);
    }

    #[test]
    fn awaiting_a_find_notification_is_distinct_from_zero_matches() {
        let mut state = json!({});
        let mut update = FindUpdate::default();
        update.result.finished = true;
        add_find_update(&mut state, Some(update));
        assert_eq!(state["find_count"], 0);
        assert_eq!(state["find_finished"], true);
        assert!(state["find_selection_rect"].is_null());

        add_find_update(&mut state, None);
        assert!(state["find_count"].is_null());
        assert!(state["find_active"].is_null());
        assert!(state["find_finished"].is_null());
    }
}
