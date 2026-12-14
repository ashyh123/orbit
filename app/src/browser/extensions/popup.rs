//! Extension action popup window and auto-sizing script bridge.

use gpui::{div, prelude::*, px, size, Context, Entity, Render, Subscription, Window};
use gpui_cef::{Webview, WebviewEvent};

use super::types::{
    compute_popup_bounds, PopupAnchor, POPUP_SHOW_ANYWAY, POPUP_SIZE_PREFIX, POPUP_SIZE_SCRIPT,
};
use super::Hub;

/// An extension's popup: its page, in a borderless window of its own, sized to
/// the page and gone when it loses focus.
pub(super) struct PopupWindow {
    page: Entity<Webview>,
    anchor: PopupAnchor,
    /// Whether it has faded in: see [`PopupWindow::show`].
    shown: bool,
    _subscriptions: Vec<Subscription>,
}

impl PopupWindow {
    pub(super) fn new(
        extension: String,
        page: Entity<Webview>,
        hub: Entity<Hub>,
        anchor: PopupAnchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // A popup can follow a link anywhere, and whatever it reaches can write
        // to the console. Sizes only count while it is the extension's own.
        let own = format!("chrome-extension://{extension}/");
        let own_size = own.clone();
        let window_id = window.window_handle().window_id();
        let activation_hub = hub.clone();
        let release_hub = hub.clone();
        // Hidden until it knows its size, so it never shows blank at the
        // wrong size and then jumps. A page that never says shows anyway.
        crate::window_chrome::set_shown(window, false);
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(POPUP_SHOW_ANYWAY).await;
            this.update_in(cx, |this, window, _| this.show(window)).ok();
        })
        .detach();
        {
            let page_ref = page.read(cx);
            if !page_ref.is_loading() && page_ref.url().starts_with(&own) {
                page_ref.eval(POPUP_SIZE_SCRIPT);
            }
        }
        let subscriptions = vec![
            cx.observe_window_activation(window, move |_, window, cx| {
                if !window.is_window_active() {
                    activation_hub.update(cx, |hub, cx| hub.close_popup_if(window_id, cx));
                }
            }),
            cx.on_release(move |_, cx| {
                cx.defer(move |cx| {
                    release_hub.update(cx, |hub, _| hub.on_popup_released(window_id));
                });
            }),
            cx.observe(&page, move |_, page, cx| {
                let page = page.read(cx);
                if !page.is_loading() && page.url().starts_with(&own) {
                    page.eval(POPUP_SIZE_SCRIPT);
                }
            }),
            cx.subscribe_in(
                &page,
                window,
                move |this, page, event: &WebviewEvent, window, cx| match event {
                    WebviewEvent::Message(message)
                        if page.read(cx).url().starts_with(&own_size) =>
                    {
                        let reported = message
                            .strip_prefix(POPUP_SIZE_PREFIX)
                            .and_then(|size| serde_json::from_str::<[f32; 2]>(size).ok());
                        if let Some([width, height]) = reported {
                            let zoom = page.read(cx).zoom_factor() as f32;
                            let next_bounds = compute_popup_bounds(
                                this.anchor,
                                size(px(width * zoom), px(height * zoom)),
                            );
                            let reveal = !this.shown;
                            this.shown = true;
                            crate::window_chrome::set_popup_frame(window, next_bounds, reveal, cx);
                        }
                    }
                    other => hub.update(cx, |hub, cx| {
                        hub.on_extension_page_event(&extension, other, cx)
                    }),
                },
            ),
        ];
        Self {
            page,
            anchor,
            shown: false,
            _subscriptions: subscriptions,
        }
    }

    fn show(&mut self, window: &mut Window) {
        if !self.shown {
            self.shown = true;
            crate::window_chrome::set_shown(window, true);
        }
    }
}

impl Render for PopupWindow {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::actions::on_webview_edit_actions(
            div().size_full().child(self.page.clone()),
            self.page.clone(),
        )
    }
}

pub(super) const POPUP_RADIUS: f32 = 10.;
