//! Settings, in a window of their own.
//!
//! They were a page in a tab, and so in the way of the tabs they are about,
//! at whatever width the page area had. Now they are a small window that
//! comes up over the browser, as Arc's do: a title to hold it by, and under
//! it the same page as before (`extensions/settings.html`), which has the row
//! of tabs across its top. There is only ever one, brought forward when asked
//! for again.

use gpui::{
    div, point, prelude::*, px, rgb, rgba, size, App, Bounds, Context, DisplayId, Entity,
    Focusable, FontWeight, Global, MouseButton, Pixels, Subscription, TitlebarOptions, Window,
    WindowBounds, WindowHandle, WindowOptions,
};
use gpui_cef::{EditCommand, Webview, WebviewEvent};

use super::{
    links::{frontmost_window, WindowStart},
    BrowserWindow,
};
use crate::{actions::*, style::*};

/// The strip above the page: the window's title, and where it is held to
/// be moved.
const TITLE_HEIGHT: f32 = 38.;
const SIZE: (f32, f32) = (760., 660.);
const MIN_SIZE: (f32, f32) = (560., 420.);

/// What the page is laid on, light and dark: `--page` in `page.css`, so the
/// title strip and the page read as one surface. Plain, whatever the color
/// of the space: on a color the small grey text of a setting's note is hard
/// to read.
const PAGE_LIGHT: u32 = 0xf6f6f6;
const PAGE_DARK: u32 = 0x1c1c1e;

/// The settings window, while there is one.
#[derive(Default)]
struct Open(Option<WindowHandle<SettingsWindow>>);
impl Global for Open {}

pub(crate) struct SettingsWindow {
    page: Entity<Webview>,
    /// The page's own address, which it is brought back to if it leaves.
    url: String,
    _watching: [Subscription; 2],
}

/// Shows the settings, at `url`, over the window whose place is `around`.
pub(super) fn show(url: String, around: Option<(Bounds<Pixels>, Option<DisplayId>)>, cx: &mut App) {
    let tab = url
        .split_once('#')
        .map(|(_, hash)| hash.to_string())
        .filter(|hash| !hash.is_empty());
    let open = cx.try_global::<Open>().and_then(|open| open.0);
    if let Some(open) = open {
        let there = open.update(cx, |this, window, cx| {
            window.activate_window();
            window.focus(&this.page.focus_handle(cx), cx);
        });
        if there.is_ok() {
            if let Some(tab) = tab {
                super::pages::post_settings_tab(&tab, cx);
            }
            return;
        }
    }
    let display_id = around.and_then(|(_, display)| display);
    let display = display_id
        .and_then(|id| cx.find_display(id))
        .or_else(|| cx.primary_display());
    let window_size = size(px(SIZE.0), px(SIZE.1 + TITLE_HEIGHT));
    let raw_bounds = match around {
        Some((around, _)) => Bounds::centered_at(around.center(), window_size),
        None => Bounds::centered(display_id, window_size, cx),
    };
    let bounds = match display.as_ref() {
        Some(display) => clamp_bounds_to_visible(raw_bounds, display.visible_bounds()),
        None => raw_bounds,
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display_id.or_else(|| display.as_ref().map(|d| d.id())),
        titlebar: Some(TitlebarOptions {
            title: Some(crate::i18n::t("设置", "Settings").into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(13.), px(12.))),
        }),
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1 + TITLE_HEIGHT))),
        ..Default::default()
    };
    let opened = cx.open_window(options, move |window, cx| {
        // Settings can be the last window open, and closing that one quits.
        window.on_window_should_close(cx, crate::ask_before_closing_the_last);
        let options = gpui_cef::WebviewOptions {
            corner_radius: 0.,
            ..BrowserWindow::page_options(&url)
        };
        let page = cx.new(|cx| Webview::new(window, cx, options));
        cx.new(|cx| SettingsWindow::new(page, url, window, cx))
    });
    match opened {
        Ok(handle) => cx.set_global(Open(Some(handle))),
        Err(error) => log::error!("could not open the settings window: {error}"),
    }
}

impl SettingsWindow {
    fn new(
        page: Entity<Webview>,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        window.focus(&page.focus_handle(cx), cx);
        Self {
            _watching: [
                cx.subscribe_in(&page, window, Self::on_page_event),
                cx.observe_in(&page, window, Self::on_page_changed),
            ],
            page,
            url,
        }
    }

    /// The settings stay the settings: a link in them that leads somewhere
    /// else opens there in the browser, and this window goes back to them.
    fn on_page_changed(&mut self, page: Entity<Webview>, _: &mut Window, cx: &mut Context<Self>) {
        let now = page.read(cx).url();
        let same_page = |a: &str, b: &str| {
            let file = |url: &str| url.split(['?', '#']).next().unwrap_or(url).to_string();
            file(a) == file(b)
        };
        if now.is_empty() || now == "about:blank" || same_page(&now, &self.url) {
            cx.notify();
            return;
        }
        page.read(cx).load_url(&self.url);
        cx.defer(move |cx| open_in_browser(now, cx));
    }

    fn on_page_event(
        &mut self,
        _: &Entity<Webview>,
        event: &WebviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Whatever a link wanted opened elsewhere opens in the browser.
            WebviewEvent::OpenUrl { url, .. } | WebviewEvent::PopupOpened { url, .. } => {
                if let WebviewEvent::PopupOpened { popup, .. } = event {
                    Webview::decline(*popup);
                }
                let url = url.clone();
                cx.defer(move |cx| open_in_browser(url, cx));
            }
            WebviewEvent::CloseRequested => crate::close_window(window, cx),
            _ => {}
        }
    }

    fn edit(&self, command: EditCommand, cx: &App) {
        self.page.read(cx).edit(command);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn review_url(&self) -> &str {
        &self.url
    }
}

/// Clamps candidate settings window bounds into `visible` (the target
/// display's `visible_bounds()`) so it never opens behind the menu bar, under
/// the Dock, or partially off-screen.
fn clamp_bounds_to_visible(bounds: Bounds<Pixels>, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    let vis_x = f32::from(visible.origin.x);
    let vis_y = f32::from(visible.origin.y);
    let vis_w = f32::from(visible.size.width);
    let vis_h = f32::from(visible.size.height);
    if !vis_w.is_finite() || !vis_h.is_finite() || vis_w <= 0. || vis_h <= 0. {
        return bounds;
    }

    let req_w = f32::from(bounds.size.width);
    let req_h = f32::from(bounds.size.height);
    let width = if req_w.is_finite() {
        req_w.clamp(0., vis_w)
    } else {
        vis_w
    };
    let height = if req_h.is_finite() {
        req_h.clamp(0., vis_h)
    } else {
        vis_h
    };

    let max_x = vis_x + (vis_w - width).max(0.);
    let max_y = vis_y + (vis_h - height).max(0.);
    let raw_x = f32::from(bounds.origin.x);
    let raw_y = f32::from(bounds.origin.y);
    let x = if raw_x.is_finite() {
        raw_x.clamp(vis_x, max_x)
    } else {
        vis_x
    };
    let y = if raw_y.is_finite() {
        raw_y.clamp(vis_y, max_y)
    } else {
        vis_y
    };

    Bounds {
        origin: point(px(x), px(y)),
        size: size(px(width), px(height)),
    }
}

/// Opens an address as a tab of the browser window in front, or in a new
/// window if there is none.
fn open_in_browser(url: String, cx: &mut App) {
    let Some(browser) = frontmost_window(cx) else {
        crate::open_window(WindowStart::urls(vec![url]), cx);
        return;
    };
    browser
        .update(cx, |this, window, cx| {
            window.activate_window();
            this.show_page(url, window, cx);
        })
        .ok();
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let surface = if is_dark() { PAGE_DARK } else { PAGE_LIGHT };
        let title = div()
            .id("settings-title")
            .role(gpui::Role::Heading)
            .aria_label(crate::i18n::t("设置", "Settings"))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .h(px(TITLE_HEIGHT))
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgba(colors().text_dim))
            .on_mouse_down(MouseButton::Left, window_drag_handle)
            .child(crate::i18n::t("设置", "Settings"));
        let el = div()
            .id("settings-window")
            .role(gpui::Role::Group)
            .aria_label(crate::i18n::t("设置", "Settings"))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(surface))
            .text_color(rgba(colors().text))
            .on_action(cx.listener(|_, _: &CloseTab, window, cx| crate::close_window(window, cx)))
            .on_action(
                cx.listener(|_, _: &CloseWindow, window, cx| crate::close_window(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Reload, _, cx| this.page.read(cx).reload()));
        crate::actions::on_edit_actions!(el, cx, |this: &mut Self, cmd, _, cx| this.edit(cmd, cx))
            .child(title)
            .child(div().flex_1().min_h_0().child(self.page.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds_rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        }
    }

    #[test]
    fn clamp_bounds_keeps_window_below_menu_bar_and_inside_visible_area() {
        // Primary display with 38px menu bar at top and 72px Dock at bottom.
        let visible = bounds_rect(0., 38., 1440., 790.);

        // Centered around a browser window near the top-left corner extends
        // behind the menu bar and off the left edge.
        let raw = bounds_rect(-120., 8., 760., 698.);
        let clamped = clamp_bounds_to_visible(raw, visible);
        assert_eq!(clamped.origin.x, px(0.));
        assert_eq!(clamped.origin.y, px(38.));
        assert_eq!(clamped.size.width, px(760.));
        assert_eq!(clamped.size.height, px(698.));

        // Centered near the bottom-right corner extends under the Dock and off
        // the right edge.
        let raw_br = bounds_rect(1000., 500., 760., 698.);
        let clamped_br = clamp_bounds_to_visible(raw_br, visible);
        assert_eq!(clamped_br.origin.x, px(1440. - 760.));
        assert_eq!(clamped_br.origin.y, px(38. + 790. - 698.));
        assert_eq!(clamped_br.size.width, px(760.));
        assert_eq!(clamped_br.size.height, px(698.));
    }

    #[test]
    fn clamp_bounds_handles_left_dock_and_small_display() {
        let visible = bounds_rect(70., 38., 640., 520.);
        let raw = bounds_rect(20., 10., 760., 698.);
        let clamped = clamp_bounds_to_visible(raw, visible);
        assert_eq!(clamped.origin.x, px(70.));
        assert_eq!(clamped.origin.y, px(38.));
        assert_eq!(clamped.size.width, px(640.));
        assert_eq!(clamped.size.height, px(520.));
    }

    #[test]
    fn clamp_bounds_preserves_already_visible_window() {
        let visible = bounds_rect(0., 38., 1440., 820.);
        let raw = bounds_rect(340., 100., 760., 698.);
        assert_eq!(clamp_bounds_to_visible(raw, visible), raw);
    }
}
