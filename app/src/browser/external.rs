//! Addresses for other apps: `mailto:`, `tel:`, `zoommtg:`, `slack:` and so on.

use std::path::PathBuf;

use gpui::{prelude::*, AnyElement, App, Context, ElementId};
pub(super) use orbit_browser_core::external::{app_scheme, decide, site_of, Verdict};
use orbit_browser_core::external::{asker, migrate, question, record, recorded, shown_site};
use serde_json::{Map, Value};

use super::{notice, BrowserWindow};

fn choices_path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join("app-links.json"))
}

fn read_choices() -> Map<String, Value> {
    choices_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .map(migrate)
        .unwrap_or_default()
}

fn save_choice(site: &str, scheme: &str, open: bool) {
    let Some(path) = choices_path() else {
        return;
    };
    let mut choices = read_choices();
    record(&mut choices, site, scheme, open);
    let written = crate::prefs::write_atomic(&path, Value::Object(choices).to_string().as_bytes());
    if let Err(error) = written {
        log::warn!("could not save which sites may open apps: {error}");
    }
}

/// A page waiting to hear whether it may open another app.
#[derive(Clone)]
pub(super) struct Ask {
    url: String,
    scheme: String,
    /// The origin of the frame that asked, which the answer is kept for.
    site: Option<String>,
    /// The origin of the page it was in.
    page: Option<String>,
    app: String,
}

impl Ask {
    pub(super) fn answer(self, open: bool, keep: bool, cx: &App) {
        if let Some(site) = self.site.as_deref().filter(|_| keep) {
            save_choice(site, &self.scheme, open);
        }
        if open {
            cx.open_url(&self.url);
        }
    }

    /// Whether this is still about the page at `page_url`, which may have
    /// moved on while nobody answered.
    pub(super) fn is_for(&self, page_url: &str) -> bool {
        self.page == site_of(page_url)
    }
}

/// What `url`, asked for by the page at `page_url`, came to.
pub(super) enum Considered {
    Done,
    Ask(Ask),
    /// Nothing on this Mac opens that scheme.
    NoApp(String),
}

/// Opens `url` in its app if that is settled, and says what is left to do.
/// `frame_url` is the frame that asked, see `WebviewEvent::ExternalUrl`.
pub(super) fn consider(
    url: &str,
    page_url: &str,
    frame_url: &str,
    user_gesture: bool,
    main_frame: bool,
    cx: &App,
) -> Considered {
    let Some(scheme) = app_scheme(url) else {
        log::warn!("not handing a page's address to another app");
        return Considered::Done;
    };
    let site = site_of(asker(page_url, frame_url, main_frame));
    let remembered = site
        .as_deref()
        .and_then(|site| recorded(&read_choices(), site, &scheme));
    match decide(remembered, user_gesture, main_frame) {
        Verdict::Ignore => Considered::Done,
        Verdict::Open => {
            cx.open_url(url);
            Considered::Done
        }
        Verdict::Ask => match crate::system::app_for_url(url) {
            Some(app) => Considered::Ask(Ask {
                url: url.to_string(),
                scheme,
                site,
                page: site_of(page_url),
                app,
            }),
            None => Considered::NoApp(scheme),
        },
    }
}

/// The strip above a page that asks. `answer` hears whether to open.
pub(super) fn render_ask(
    ask: &Ask,
    answer: impl Fn(bool, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let button = |label: &'static str, open: bool| {
        let answer = answer.clone();
        notice::button(ElementId::Name(label.into()), label, open)
            .on_click(move |_, _, cx| answer(open, cx))
            .into_any_element()
    };
    let asked_by = ask
        .site
        .as_deref()
        .map(|site| format!("Asked by {}", shown_site(site)));
    notice::card(
        "app-link",
        "external-link",
        notice::text(question(&ask.app), asked_by),
        vec![button("Block", false), button("Open", true)],
    )
}

impl BrowserWindow {
    pub(super) fn on_external_url(
        &mut self,
        tab_id: u64,
        url: &str,
        frame_url: &str,
        user_gesture: bool,
        main_frame: bool,
        cx: &mut Context<Self>,
    ) {
        // Nothing hands off to another app during a first run: only a tab
        // behind the welcome page could ask, which nobody is looking at.
        if self.is_onboarding() {
            log::debug!("not opening another app during a first run");
            return;
        }
        let page_url = self
            .all_tabs()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url(cx))
            .unwrap_or_default();
        match consider(url, &page_url, frame_url, user_gesture, main_frame, cx) {
            Considered::Done => {}
            Considered::Ask(ask) => {
                self.links.asks.insert(tab_id, ask);
                cx.notify();
            }
            Considered::NoApp(scheme) => {
                if user_gesture {
                    self.show_toast(format!("No app opens {scheme}: links"), cx);
                }
            }
        }
    }

    /// The active page's question, as a strip above it.
    pub(super) fn render_app_prompt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tab = self.active_tab()?;
        let id = tab.id;
        let ask = self.links.asks.get(&id)?;
        if !ask.is_for(&tab.url(cx)) {
            return None;
        }
        let browser = cx.entity().downgrade();
        let answer = move |open, cx: &mut App| {
            browser
                .update(cx, |this, cx| {
                    if let Some(ask) = this.links.asks.remove(&id) {
                        ask.answer(open, !this.is_private(), cx);
                    }
                    cx.notify();
                })
                .ok();
        };
        Some(render_ask(ask, answer).into_any_element())
    }
}
