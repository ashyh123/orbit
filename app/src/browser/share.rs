//! Sharing a screen or a window.
//!
//! CEF has no picker: `getDisplayMedia` gets the main display, always. So
//! `page_scripts/display_capture.js` asks here first, the picker below lets
//! the user choose, and the page then captures that source by id through
//! `getUserMedia`. While it does, the sidebar shows a Stop Sharing control.
//!
//! That control goes when the engine says the page's video capture has
//! ended, or when the script says the tracks it handed out have all stopped.
//! The engine's word is about all video, so in a call with the camera on it
//! never comes: the script's word is what ends the share then. Stop asks the
//! script to stop its tracks, the screen's and nothing else, so the call and
//! its camera go on, as in Chrome; the page hears `ended` and updates its own
//! UI. The same goes when the page stops presenting by itself.
//!
//! The script's word is trusted for shares it handed out (it says `sharing`),
//! with the channel token, so the page cannot forge it; a page that copies a
//! track behind the script's back can still keep capturing after the control
//! has gone, which needs the engine to report screen capture apart from the
//! camera to close. Shares the script never saw, like one started in a frame,
//! where it does not run, wait for the engine. If Stop gets no answer, the
//! page is reloaded, which always ends capture: straight away if the page is
//! not using the microphone, otherwise only once the user presses the
//! control a second time, now labelled Reload, since that ends the call.
//!
//! CEF does not tell the app which source a page asks for, only that it asks
//! for one. So choosing a source sets aside one strip-free screen request for
//! that tab and site, and the script has to arm it right before it asks for
//! the source: the app answers `armed`, and only the first screen request
//! the engine reports after that, within a second, gets through. The script
//! keeps hold of everything it calls from the moment it loads, so nothing the
//! page does later can step in between and change what it asks for. Any other
//! desktop capture, the page's own included, goes through the strip. What
//! still cannot be checked here is the source id in the request itself: that
//! takes a change to CEF (`patches/cef/drafts/README-screen-source.md`).

use std::{collections::HashMap, sync::Arc, time::Instant};

use gpui::{
    div, img, point, prelude::*, px, rgb, rgba, size, AnyElement, App, Bounds, Context, ElementId,
    Entity, FocusHandle, FontWeight, ImageSource, KeyDownEvent, MouseButton, ObjectFit,
    RenderImage, SharedString, Window, WindowHandle,
};
use gpui_cef::{MediaPermissions, Webview};
use orbit_browser_core::share::{
    parse, Fallback, Message, ShareState, CHANNEL, RECEIVER, STOP_GRACE, TICKET_LIFETIME,
};
pub(super) use orbit_browser_core::share::{Share, PREFIX};
use serde_json::{json, Value};

use super::{
    close_overlay,
    page_events::{channel_trusts, open_channel},
    BrowserWindow,
};
use crate::{
    i18n::{t, tf},
    page_channel::origin_of,
    screen_capture::{self, Source, SourceKind},
    style::*,
    url::display_host,
};

const SHARE_RED: u32 = 0xff6b6b;
const PICKER_WIDTH: f32 = 620.;
const PICKER_HEIGHT: f32 = 500.;
const CARD_WIDTH: f32 = 180.;
const CARD_PICTURE_HEIGHT: f32 = 108.;
/// Where to go in System Settings to allow Screen Recording.
const PRIVACY_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

struct OpenPicker {
    window: WindowHandle<SharePicker>,
    tab: u64,
    request: String,
    /// The site that asked, which the picker names.
    origin: String,
}

/// One window's sharing.
#[derive(Default)]
pub(super) struct Sharing {
    state: ShareState,
    picker: Option<OpenPicker>,
}

/// Answers a script's hello with its token.
fn say_hello(webview: &Entity<Webview>, origin: &str, cx: &mut App) {
    let token = open_channel(webview, CHANNEL, origin, cx);
    let reply = json!({ "token": token });
    webview
        .read(cx)
        .send_page_reply(RECEIVER, origin, &reply.to_string());
}

/// Hands `reply` to the page's script, with the token that tells it the
/// reply is the app's: the page can call the script's receiver too, and must
/// not get to say which source was picked.
fn reply_to_share(webview: &Entity<Webview>, mut reply: Value, cx: &mut App) {
    let Some(origin) = origin_of(&webview.read(cx).url()) else {
        return;
    };
    reply["token"] = Value::String(open_channel(webview, CHANNEL, &origin, cx));
    webview
        .read(cx)
        .send_page_reply(RECEIVER, &origin, &reply.to_string());
}

/// See [`super::page_events::wants_a_tab`].
pub(super) fn wants_a_tab(webview: &Entity<Webview>, text: &str, cx: &mut App) -> bool {
    let (Some((message, token)), Some(origin)) = (parse(text), origin_of(&webview.read(cx).url()))
    else {
        return false;
    };
    if message == Message::Hello {
        say_hello(webview, &origin, cx);
        return false;
    }
    message != Message::Ready && channel_trusts(webview, CHANNEL, token.as_deref(), &origin, cx)
}

impl BrowserWindow {
    /// Lets a chosen source through without a strip, and notices a tab going
    /// away with its capture.
    pub(super) fn watch_sharing(
        tab_id: u64,
        webview: &Entity<Webview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.observe(webview, move |this, webview, cx| {
            let video = webview.read(cx).media_access().camera;
            if this.sharing.state.video_reported(tab_id, video) {
                cx.notify();
            }
            let page = webview.read(cx);
            let screen: Vec<(u64, String)> = page
                .permission_requests()
                .into_iter()
                .filter(|request| is_screen_only(&request.wants))
                .map(|request| (request.id, request.origin))
                .collect();
            if screen.is_empty() {
                return;
            }
            let chosen = this
                .sharing
                .state
                .take_ticket(tab_id, &screen, Instant::now());
            if let Some(id) = chosen {
                page.answer_permission(id, true);
                this.share_started(tab_id, cx);
            }
        })
        .detach();
        let handle = window.window_handle().downcast::<BrowserWindow>();
        cx.observe_release(webview, move |this, _, cx| {
            this.sharing.state.ended(tab_id);
            this.close_picker_of(tab_id, cx);
            if let Some(handle) = handle {
                this.forget_notifications(tab_id, handle, cx);
            }
            cx.notify();
        })
        .detach();
    }

    /// The user allowed the screen in the strip: the way in when the script
    /// fell back on the original `getDisplayMedia`, or was not there at all.
    pub(super) fn on_screen_allowed(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        self.share_started(tab_id, cx);
    }

    fn share_started(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        self.sharing.state.started(tab_id);
        if let Some(number) = self.sharing.state.share_of(tab_id) {
            self.expire_share(tab_id, number, cx);
        }
        cx.notify();
    }

    /// A share the engine never reports was refused or failed on the way, so
    /// there is nothing to stop.
    fn expire_share(&self, tab_id: u64, number: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TICKET_LIFETIME).await;
            this.update(cx, |this, cx| {
                if this.sharing.state.expire(tab_id, number) {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Lets go of a tab going to another window. A picker open for it is
    /// turned down: the page would have to answer to a window it has left.
    pub(super) fn share_leaving(
        &mut self,
        tab_id: u64,
        webview: Option<&Entity<Webview>>,
        cx: &mut App,
    ) -> Option<Share> {
        let picker = self.sharing.picker.take_if(|open| open.tab == tab_id);
        if let Some(open) = picker {
            if let Some(webview) = webview {
                let reply = json!({ "id": open.request, "event": "cancelled" });
                reply_to_share(webview, reply, cx);
            }
            close_overlay(open.window.into(), cx);
        }
        let share = self.sharing.state.active.get(&tab_id).copied();
        self.sharing.state.ended(tab_id);
        share
    }

    /// The other end of [`Self::share_leaving`].
    pub(super) fn share_arrived(&mut self, tab_id: u64, share: Share, cx: &mut Context<Self>) {
        let number = self.sharing.state.adopt(tab_id, share);
        self.expire_share(tab_id, number, cx);
    }

    /// A message from a page's capture script.
    pub(super) fn on_share_message(
        &mut self,
        tab_id: u64,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some((message, token)), Some(webview)) = (parse(text), self.tab_webview(tab_id))
        else {
            return;
        };
        let Some(origin) = origin_of(&webview.read(cx).url()) else {
            return;
        };
        if message == Message::Hello {
            say_hello(&webview, &origin, cx);
            return;
        }
        if !channel_trusts(&webview, CHANNEL, token.as_deref(), &origin, cx) {
            return;
        }
        match message {
            Message::Hello => {}
            // Nothing set aside for the last document is for this one. If it
            // was sharing, the engine will say when that has ended.
            Message::Ready => {
                self.sharing.state.new_document(tab_id);
                self.close_picker_of(tab_id, cx);
            }
            Message::Sharing => self.sharing.state.script_sharing(tab_id),
            Message::Stopped => {
                self.sharing.state.script_stopped(tab_id);
            }
            Message::Pick { id } => {
                // Only the page in front of the user may interrupt, and only
                // one at a time.
                let allowed = self.active == Some(tab_id)
                    && window.is_window_active()
                    && self.sharing.picker.is_none();
                let opened = allowed && self.open_picker(tab_id, &id, &origin, window, cx);
                let event = if opened { "opened" } else { "refused" };
                reply_to_share(&webview, json!({ "id": id, "event": event }), cx);
            }
            // The script asks for the source as soon as it hears back, and
            // nothing waiting before now was its request.
            Message::Capturing { id } => {
                let newest = webview
                    .read(cx)
                    .permission_requests()
                    .iter()
                    .map(|request| request.id)
                    .max()
                    .unwrap_or(0);
                let armed = self
                    .sharing
                    .state
                    .arm(tab_id, &origin, newest, Instant::now());
                let event = if armed { "armed" } else { "refused" };
                reply_to_share(&webview, json!({ "id": id, "event": event }), cx);
            }
            // Any share already running goes on, and one that never started
            // expires.
            Message::Failed { id } => {
                self.sharing.state.clear_ticket(tab_id);
                reply_to_share(&webview, json!({ "id": id, "event": "retry" }), cx);
            }
        }
        cx.notify();
    }

    fn open_picker(
        &mut self,
        tab_id: u64,
        request: &str,
        origin: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(browser) = window.window_handle().downcast::<BrowserWindow>() else {
            return false;
        };
        let has_access = screen_capture::has_access();
        if !has_access {
            screen_capture::request_access();
        }
        let sources = if has_access {
            screen_capture::sources()
        } else {
            Vec::new()
        };
        let parent = window.bounds();
        let panel = size(px(PICKER_WIDTH), px(PICKER_HEIGHT));
        let options = crate::ui::popup_window_options(
            Bounds {
                origin: point(
                    parent.origin.x + (parent.size.width - panel.width) / 2.,
                    parent.origin.y + (parent.size.height - panel.height) / 2.,
                ),
                size: panel,
            },
            window.display(cx).map(|display| display.id()),
            true,
            true,
            false,
            None,
        );
        let parent = cx.entity();
        let host = SharedString::from(display_host(origin));
        let request = request.to_string();
        let asked = request.clone();
        let opened = cx.open_window(options, move |window, cx| {
            cx.observe_release_in(&parent, window, |_, window, _| window.remove_window())
                .detach();
            cx.new(|cx| {
                SharePicker::new(
                    browser, tab_id, request, host, has_access, sources, window, cx,
                )
            })
        });
        match opened {
            Ok(handle) => {
                self.sharing.picker = Some(OpenPicker {
                    window: handle,
                    tab: tab_id,
                    request: asked,
                    origin: origin.to_string(),
                });
                true
            }
            Err(error) => {
                log::error!("could not open the share picker: {error}");
                false
            }
        }
    }

    fn close_picker_of(&mut self, tab_id: u64, cx: &mut App) {
        if self
            .sharing
            .picker
            .as_ref()
            .is_some_and(|open| open.tab == tab_id)
        {
            if let Some(open) = self.sharing.picker.take() {
                close_overlay(open.window.into(), cx);
            }
        }
    }

    /// The picker closed, on `source` or on nothing.
    fn on_picked(
        &mut self,
        tab_id: u64,
        request: &str,
        source: Option<SourceKind>,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self
            .sharing
            .picker
            .take_if(|open| open.tab == tab_id && open.request == request)
        else {
            return;
        };
        let Some(webview) = self.tab_webview(tab_id) else {
            return;
        };
        let reply = match source {
            Some(source) => {
                self.sharing
                    .state
                    .source_chosen(tab_id, &picker.origin, Instant::now());
                json!({ "id": request, "event": "picked", "source": source.media_id() })
            }
            None => json!({ "id": request, "event": "cancelled" }),
        };
        reply_to_share(&webview, reply, cx);
    }

    /// Stops a tab's capture by asking the page's script, which holds the
    /// screen's tracks and stops only those. If that goes unanswered, the
    /// page is reloaded, at once unless that would cut off a call; then on
    /// the user's second press.
    fn stop_sharing(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        let (Some(webview), Some(share)) = (
            self.tab_webview(tab_id),
            self.sharing.state.share_of(tab_id),
        ) else {
            return;
        };
        if self.sharing.state.confirming(tab_id) {
            webview.read(cx).reload();
            self.sharing.state.ended(tab_id);
            cx.notify();
            return;
        }
        reply_to_share(&webview, json!({ "stop": true }), cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STOP_GRACE).await;
            this.update(cx, |this, cx| {
                let call = webview.read(cx).media_access().microphone;
                match this.sharing.state.stop_unanswered(tab_id, share, call) {
                    Some(Fallback::Reload) => {
                        webview.read(cx).reload();
                        this.sharing.state.ended(tab_id);
                        this.show_toast(
                            t(
                                "页面仍在共享，已重新加载。",
                                "The page kept sharing, so it was reloaded.",
                            ),
                            cx,
                        );
                    }
                    Some(Fallback::Confirm) => this.show_toast(
                        t(
                            "页面没有停止共享。再按一次“重新加载”会重新加载页面，通话将中断。",
                            "The page kept sharing. Press Reload to reload it, which ends the call.",
                        ),
                        cx,
                    ),
                    None => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A lasting row per tab sharing, in any space, above the space switcher.
    pub(super) fn render_sharing(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rows: Vec<_> = self
            .all_tabs()
            .filter(|tab| self.sharing.state.share_of(tab.id).is_some())
            .map(|tab| self.render_share_row(tab.id, &tab.url(cx), cx))
            .collect();
        (!rows.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap_1()
                .py_1()
                .children(rows)
                .into_any_element()
        })
    }

    fn render_share_row(&self, tab_id: u64, url: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let host = display_host(url);
        div()
            .id(ElementId::NamedInteger("share".into(), tab_id))
            .flex()
            .items_center()
            .gap_2()
            .h(px(34.))
            .pl_2()
            .pr_1()
            .rounded(px(8.))
            .bg(rgba(0xff6b6b24))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| this.activate(tab_id, window, cx)))
            .child(icon("screen-share", rgb(SHARE_RED)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(rgba(colors().text))
                    .child(SharedString::from(tf(
                        || format!("正在与 {host} 共享"),
                        || format!("Sharing with {host}"),
                    ))),
            )
            .child(
                div()
                    .id(ElementId::NamedInteger("stop-share".into(), tab_id))
                    .flex_shrink_0()
                    .px_2()
                    .py(px(3.))
                    .rounded(px(6.))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(SHARE_RED))
                    .hover(|style| style.bg(rgba(0xff6b6b33)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.stop_sharing(tab_id, cx);
                    }))
                    .child(if self.sharing.state.confirming(tab_id) {
                        t("重新加载", "Reload")
                    } else {
                        t("停止", "Stop")
                    }),
            )
    }
}

fn is_screen_only(wants: &MediaPermissions) -> bool {
    wants.screen && !wants.camera && !wants.microphone
}

/// Where the user chooses what to share. It floats in a window of its own,
/// since nothing in the browser window can cover a page.
pub(super) struct SharePicker {
    browser: WindowHandle<BrowserWindow>,
    tab: u64,
    request: String,
    host: SharedString,
    has_access: bool,
    sources: Vec<Source>,
    thumbnails: HashMap<usize, Arc<RenderImage>>,
    selected: Option<usize>,
    finished: bool,
    focus: FocusHandle,
}

impl SharePicker {
    #[allow(clippy::too_many_arguments)]
    fn new(
        browser: WindowHandle<BrowserWindow>,
        tab: u64,
        request: String,
        host: SharedString,
        has_access: bool,
        sources: Vec<Source>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_release(|this, cx| {
            let remaining = std::mem::take(&mut this.thumbnails);
            if !remaining.is_empty() {
                cx.defer(move |cx| {
                    for img in remaining.into_values() {
                        cx.drop_image(img, None);
                    }
                });
            }
            if !this.finished {
                this.finished = true;
                let browser = this.browser;
                let tab = this.tab;
                let request = std::mem::take(&mut this.request);
                cx.defer(move |cx| {
                    browser
                        .update(cx, |browser, _, cx| {
                            browser.on_picked(tab, &request, None, cx);
                        })
                        .ok();
                });
            }
        })
        .detach();
        let kinds: Vec<SourceKind> = sources.iter().map(|source| source.kind).collect();
        // One by one, so that the list is usable right away and fills in.
        cx.spawn(async move |this, cx| {
            for (index, kind) in kinds.into_iter().enumerate() {
                let picture = cx
                    .background_spawn(async move { screen_capture::thumbnail(kind) })
                    .await;
                let Some(picture) = picture.and_then(render_thumbnail) else {
                    continue;
                };
                let open = this.update(cx, |this, cx| {
                    if let Some(old) = this.thumbnails.insert(index, picture) {
                        cx.defer(move |cx| cx.drop_image(old, None));
                    }
                    cx.notify();
                });
                if open.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            browser,
            tab,
            request,
            host,
            has_access,
            sources,
            thumbnails: HashMap::new(),
            selected: None,
            finished: false,
            focus,
        }
    }

    fn finish(&mut self, share: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.finished = true;
        let source = self
            .selected
            .filter(|_| share)
            .and_then(|index| self.sources.get(index))
            .map(|source| source.kind);
        for (_, img) in self.thumbnails.drain() {
            cx.drop_image(img, Some(window));
        }
        let (tab, request) = (self.tab, std::mem::take(&mut self.request));
        self.browser
            .update(cx, |browser, _, cx| {
                browser.on_picked(tab, &request, source, cx)
            })
            .ok();
        window.remove_window();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.finish(false, window, cx),
            "enter" if self.selected.is_some() => self.finish(true, window, cx),
            _ => {}
        }
    }

    fn render_section(
        &self,
        title: &'static str,
        wanted: fn(&SourceKind) -> bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let cards: Vec<_> = self
            .sources
            .iter()
            .enumerate()
            .filter(|(_, source)| wanted(&source.kind))
            .map(|(index, source)| self.render_card(index, source, cx))
            .collect();
        (!cards.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(colors().text_dim))
                        .child(title),
                )
                .child(div().flex().flex_wrap().gap_2().children(cards))
                .into_any_element()
        })
    }

    fn render_card(
        &self,
        index: usize,
        source: &Source,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.selected == Some(index);
        let picture = self.thumbnails.get(&index).cloned();
        div()
            .id(("source", index))
            .flex()
            .flex_col()
            .gap_1()
            .w(px(CARD_WIDTH))
            .p_1()
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(if selected {
                colors().accent
            } else {
                0x00000000
            }))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(index);
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .h(px(CARD_PICTURE_HEIGHT))
                    .rounded(px(6.))
                    .overflow_hidden()
                    .bg(rgba(colors().glass))
                    .map(|frame| match picture {
                        Some(picture) => frame.child(
                            img(ImageSource::Render(picture))
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        ),
                        None => frame.child(icon(
                            if matches!(source.kind, SourceKind::Screen(_)) {
                                "screen-share"
                            } else {
                                "world"
                            },
                            rgba(colors().text_dim),
                        )),
                    }),
            )
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(rgba(colors().text))
                    .child(SharedString::from(source.name.clone())),
            )
    }

    fn render_button(
        &self,
        id: &'static str,
        label: &'static str,
        primary: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_3()
            .py(px(5.))
            .rounded(px(8.))
            .text_sm()
            .cursor_pointer()
            .when(primary, |button| {
                button
                    .bg(rgba(colors().accent))
                    .text_color(rgba(colors().on_accent))
                    .font_weight(FontWeight::MEDIUM)
                    .hover(|style| style.opacity(0.9))
            })
            .when(!primary, |button| {
                button
                    .text_color(rgba(colors().text_dim))
                    .hover(|style| style.bg(rgba(colors().glass_hover)))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(label)
    }

    /// What the user sees until macOS lets Orbit look at the screen. Nothing
    /// can be listed before that, and capturing would give the page a blank
    /// picture.
    fn render_no_access(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .justify_center()
            .gap_2()
            .px_4()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(colors().text))
                    .child(t(
                        concat!(crate::brand::short_name!(), " 需要屏幕录制权限"),
                        concat!(
                            crate::brand::short_name!(),
                            " needs Screen Recording permission"
                        ),
                    )),
            )
            .child(div().text_sm().text_color(rgba(colors().text_dim)).child(t(
                concat!(
                    "请在“隐私与安全性”中开启 ",
                    crate::brand::name!(),
                    "，然后重新打开 ",
                    crate::brand::short_name!(),
                    "。",
                ),
                concat!(
                    "Turn on ",
                    crate::brand::name!(),
                    " in Privacy & Security, then reopen ",
                    crate::brand::short_name!(),
                    "."
                ),
            )))
            .child(div().flex().pt_2().child(self.render_button(
                "open-settings",
                t("打开系统设置", "Open System Settings"),
                true,
                |_, _, cx| cx.open_url(PRIVACY_SETTINGS),
                cx,
            )))
    }
}

impl Render for SharePicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = div()
            .id("share-sources")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .overflow_y_scroll()
            .children(self.render_section(
                t("屏幕", "Screens"),
                |kind| matches!(kind, SourceKind::Screen(_)),
                cx,
            ))
            .children(self.render_section(
                t("窗口", "Windows"),
                |kind| matches!(kind, SourceKind::Window(_)),
                cx,
            ));
        floating_glass()
            .id("share-picker")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(px(14.))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, window_drag_handle)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(colors().text))
                    .child(SharedString::from(tf(
                        || format!("选择要与 {} 共享的内容", self.host),
                        || format!("Choose what to share with {}", self.host),
                    ))),
            )
            .map(|panel| {
                if self.has_access {
                    panel.child(list)
                } else {
                    panel.child(self.render_no_access(cx))
                }
            })
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .justify_end()
                    .gap_1()
                    .child(self.render_button(
                        "cancel-share",
                        t("取消", "Cancel"),
                        false,
                        |this, window, cx| this.finish(false, window, cx),
                        cx,
                    ))
                    .when(self.has_access, |row| {
                        row.child(
                            div()
                                .when(self.selected.is_none(), |button| button.opacity(0.5))
                                .child(self.render_button(
                                    "confirm-share",
                                    t("共享", "Share"),
                                    true,
                                    |this, window, cx| {
                                        if this.selected.is_some() {
                                            this.finish(true, window, cx);
                                        }
                                    },
                                    cx,
                                )),
                        )
                    }),
            )
    }
}

fn render_thumbnail(picture: screen_capture::Thumbnail) -> Option<Arc<RenderImage>> {
    let frame = image::RgbaImage::from_raw(picture.width, picture.height, picture.bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(frame)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_screen_request_can_use_a_chosen_source() {
        let screen = MediaPermissions {
            screen: true,
            ..Default::default()
        };
        assert!(is_screen_only(&screen));
        assert!(!is_screen_only(&MediaPermissions {
            camera: true,
            ..screen
        }));
        assert!(!is_screen_only(&MediaPermissions::default()));
    }
}
