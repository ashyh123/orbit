//! Which engine a tab's page is in: Chromium, or for streaming sites WebKit.

use gpui::{Context, Entity, Window};
use gpui_cef::{Engine, Webview};
use orbit_browser_core::engines::{self as core, PageEngine};

use super::BrowserWindow;

fn to_engine(engine: PageEngine) -> Engine {
    match engine {
        PageEngine::Chromium => Engine::Chromium,
        PageEngine::WebKit => Engine::WebKit,
    }
}

fn from_engine(engine: Engine) -> PageEngine {
    match engine {
        Engine::Chromium => PageEngine::Chromium,
        Engine::WebKit => PageEngine::WebKit,
    }
}

/// The engine an address is shown in, or `None` for one that says nothing
/// about it: an empty one, `about:blank`, or a page of the browser's own.
pub(super) fn engine_for(url: &str) -> Option<Engine> {
    core::engine_for(url).map(to_engine)
}

/// The engine a page that is in `has` belongs in once it is at `url`.
fn engine_after(url: &str, has: Engine) -> Option<Engine> {
    core::engine_after(url, from_engine(has)).map(to_engine)
}

impl BrowserWindow {
    /// The engine a new page at `url` gets in this window.
    pub(super) fn engine_at(&self, url: &str) -> Engine {
        if self.is_private() {
            return Engine::Chromium;
        }
        engine_for(url).unwrap_or(Engine::Chromium)
    }

    /// Keeps a tab's page in the engine its address wants. Runs whenever the
    /// page says something has changed.
    pub(super) fn follow_engine(
        &mut self,
        tab_id: u64,
        webview: &Entity<Webview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_private() {
            return;
        }
        let (url, has) = {
            let page = webview.read(cx);
            (page.url(), page.engine())
        };
        if engine_after(&url, has).is_none_or(|wanted| wanted == has) {
            return;
        }
        // Not from in here: this is the old page speaking, and it is about
        // to go.
        cx.defer_in(window, move |this, window, cx| {
            this.change_engine(tab_id, window, cx)
        });
    }

    /// Gives a tab a page in the engine its address wants, in place of the
    /// one it has.
    fn change_engine(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((url, has, profile)) = self.tab_mut(tab_id).and_then(|tab| {
            let page = tab.webview.as_ref()?.read(cx);
            Some((page.url(), page.engine(), tab.profile.clone()))
        }) else {
            return;
        };
        // Asked for more than once, or the page has moved on since.
        if engine_after(&url, has).is_none_or(|wanted| wanted == has) {
            return;
        }
        let showing = self.active == Some(tab_id);
        let page = self.build_webview(tab_id, &url, profile.as_deref(), !showing, window, cx);
        let Some(tab) = self.tab_mut(tab_id) else {
            return;
        };
        // The old page goes with this: its view is taken out of the window.
        tab.webview = Some(page.clone());
        tab.favicon_version = 0;
        tab.crashed = None;
        if showing && self.command_bar.is_none() {
            window.focus(&gpui::Focusable::focus_handle(page.read(cx), cx), cx);
        }
        cx.notify();
    }
}
