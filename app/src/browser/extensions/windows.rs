//! Extension pages that are not tabs: windows of their own, sign-in windows,
//! and side panels. Wallets lean on the first: a signing request is a small
//! window, and closing it means no.

use gpui::{
    div, point, prelude::*, px, rgba, size, AnyElement, App, Bounds, Context, CursorStyle, Entity,
    Focusable, MouseButton, MouseDownEvent, Pixels, Render, Role, SharedString, Subscription,
    TitlebarOptions, WeakEntity, Window, WindowBounds, WindowHandle, WindowOptions,
};
use gpui_cef::{Webview, WebviewEvent, WebviewOptions};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

use super::{Hub, Outcome, Snapshot, Waiting};
use crate::{
    browser::{BrowserWindow, PAGE_MARGIN, PAGE_MIN_WIDTH, PAGE_RADIUS},
    extensions::{access, identity},
    style::*,
};

/// What an extension is told when it asks for something a first run has no
/// room for: a window, popup or panel over the welcome page.
pub(super) const NOT_YET: &str = "The browser isn't open yet";

/// Whether `windows.create` asks for a window of its own: see `create_window`.
pub(super) fn is_popup(data: &Value) -> bool {
    matches!(data["type"].as_str(), Some("popup" | "panel"))
}

pub(in crate::browser) const PANEL_DEFAULT_WIDTH: f32 = 360.;
pub(in crate::browser) const PANEL_MIN_WIDTH: f32 = 280.;
pub(in crate::browser) const PANEL_MAX_WIDTH: f32 = 720.;
pub(in crate::browser) const PANEL_DIVIDER_WIDTH: f32 = 8.;
const PANEL_HEADER_HEIGHT: f32 = 30.;
const PANEL_COLLAPSED_RAIL_WIDTH: f32 = 28.;

fn panel_should_hide(panel_key: PanelKey, visible_key: Option<PanelKey>, collapsed: bool) -> bool {
    collapsed || Some(panel_key) != visible_key
}

pub(in crate::browser) fn extension_panel_max_width(
    window_width: f32,
    docked_sidebar_width: f32,
) -> f32 {
    (window_width - docked_sidebar_width - PAGE_MIN_WIDTH - PANEL_DIVIDER_WIDTH - PAGE_MARGIN)
        .clamp(PANEL_MIN_WIDTH, PANEL_MAX_WIDTH)
}

pub(in crate::browser) fn extension_panel_drag_width(
    start_x: f32,
    start_width: f32,
    current_x: f32,
    max_width: f32,
) -> f32 {
    (start_width + (start_x - current_x)).clamp(PANEL_MIN_WIDTH, max_width)
}
const WINDOW_DEFAULT_WIDTH: f32 = 480.;
const WINDOW_DEFAULT_HEIGHT: f32 = 640.;
const WINDOW_MIN: f32 = 200.;
const WINDOW_MAX: f32 = 4000.;
const UPDATE_MIN_WIDTH: f32 = 200.;
const UPDATE_MAX_WIDTH: f32 = 3840.;
const UPDATE_MIN_HEIGHT: f32 = 160.;
const UPDATE_MAX_HEIGHT: f32 = 2160.;
const UPDATE_MIN_LEFT: f32 = -3840.;
const UPDATE_MAX_LEFT: f32 = 3840.;
const UPDATE_MIN_TOP: f32 = -2160.;
const UPDATE_MAX_TOP: f32 = 2160.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowStateUpdate {
    Minimized,
    Normal,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct WindowUpdateSpec {
    pub(super) focus: bool,
    pub(super) state: Option<WindowStateUpdate>,
    pub(super) origin: Option<gpui::Point<Pixels>>,
    pub(super) size: Option<gpui::Size<Pixels>>,
}

/// Parses and clamps `chrome.windows.update` bounds, focus, and state fields.
pub(super) fn parse_window_update(info: &Value, current: Bounds<Pixels>) -> WindowUpdateSpec {
    let focus = info["focused"] == true;
    let state = match info["state"].as_str() {
        Some("minimized") => Some(WindowStateUpdate::Minimized),
        Some("normal") => Some(WindowStateUpdate::Normal),
        Some("fullscreen") => Some(WindowStateUpdate::Fullscreen),
        _ => None,
    };
    let finite = |key: &str| {
        info[key]
            .as_f64()
            .filter(|value| value.is_finite())
            .map(|value| value as f32)
    };
    let width = finite("width").map(|w| w.clamp(UPDATE_MIN_WIDTH, UPDATE_MAX_WIDTH));
    let height = finite("height").map(|h| h.clamp(UPDATE_MIN_HEIGHT, UPDATE_MAX_HEIGHT));
    let resized = if width.is_some() || height.is_some() {
        Some(size(
            px(width
                .unwrap_or(f32::from(current.size.width))
                .clamp(UPDATE_MIN_WIDTH, UPDATE_MAX_WIDTH)),
            px(height
                .unwrap_or(f32::from(current.size.height))
                .clamp(UPDATE_MIN_HEIGHT, UPDATE_MAX_HEIGHT)),
        ))
    } else {
        None
    };
    let left = finite("left").map(|x| x.clamp(UPDATE_MIN_LEFT, UPDATE_MAX_LEFT));
    let top = finite("top").map(|y| y.clamp(UPDATE_MIN_TOP, UPDATE_MAX_TOP));
    let origin = if left.is_some() || top.is_some() {
        Some(point(
            px(left
                .unwrap_or(f32::from(current.origin.x))
                .clamp(UPDATE_MIN_LEFT, UPDATE_MAX_LEFT)),
            px(top
                .unwrap_or(f32::from(current.origin.y))
                .clamp(UPDATE_MIN_TOP, UPDATE_MAX_TOP)),
        ))
    } else {
        None
    };
    WindowUpdateSpec {
        focus,
        state,
        origin,
        size: resized,
    }
}

#[cfg(target_os = "macos")]
fn ns_window_ptr(window: &Window) -> Option<*mut objc2::runtime::AnyObject> {
    use objc2::msg_send;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    let view = handle.ns_view.as_ptr() as *mut objc2::runtime::AnyObject;
    let ns_window: *mut objc2::runtime::AnyObject = unsafe { msg_send![&*view, window] };
    (!ns_window.is_null()).then_some(ns_window)
}

#[cfg(target_os = "macos")]
fn deminiaturize_window(window: &Window) {
    use objc2::{msg_send, runtime::AnyObject};
    let Some(ns_window) = ns_window_ptr(window) else {
        return;
    };
    unsafe {
        let minimized: bool = msg_send![&*ns_window, isMiniaturized];
        if minimized {
            let _: () = msg_send![&*ns_window, deminiaturize: std::ptr::null::<AnyObject>()];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn deminiaturize_window(_window: &Window) {}

#[cfg(target_os = "macos")]
fn move_window_to(window: &Window, origin: gpui::Point<Pixels>, cx: &App) {
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    use objc2_foundation::{NSPoint, NSRect};
    let Some(ns_window) = ns_window_ptr(window) else {
        return;
    };
    let Some(ns_window) = (unsafe { Retained::retain(ns_window) }) else {
        return;
    };
    // Defer AppKit frame mutation to the next run-loop turn so synchronous
    // `windowDidMove:` -> `bounds_changed` callbacks never re-enter GPUI while
    // `App` / `Window` are borrowed.
    cx.foreground_executor()
        .spawn(async move {
            unsafe {
                let mut screen: *mut AnyObject = msg_send![&*ns_window, screen];
                if screen.is_null() {
                    let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
                    let count: usize = msg_send![screens, count];
                    if count == 0 {
                        return;
                    }
                    screen = msg_send![screens, objectAtIndex: 0usize];
                }
                let screen_frame: NSRect = msg_send![screen, frame];
                let top_left = NSPoint::new(
                    screen_frame.origin.x + f32::from(origin.x) as f64,
                    screen_frame.origin.y + screen_frame.size.height - f32::from(origin.y) as f64,
                );
                let _: () = msg_send![&*ns_window, setFrameTopLeftPoint: top_left];
            }
        })
        .detach();
}

#[cfg(not(target_os = "macos"))]
fn move_window_to(_window: &Window, _origin: gpui::Point<Pixels>, _cx: &App) {}

fn apply_window_update(window: &mut Window, info: &Value, allow_focus: bool, cx: &App) {
    let spec = parse_window_update(info, window.bounds());
    match spec.state {
        Some(WindowStateUpdate::Minimized) => window.minimize_window(),
        Some(WindowStateUpdate::Fullscreen) => {
            if !window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        Some(WindowStateUpdate::Normal) => {
            deminiaturize_window(window);
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        None => {}
    }
    if spec.focus && allow_focus {
        deminiaturize_window(window);
        window.activate_window();
    }
    let floating = !matches!(
        spec.state,
        Some(WindowStateUpdate::Minimized | WindowStateUpdate::Fullscreen)
    ) && !window.is_fullscreen();
    if floating {
        if let Some(resized) = spec.size {
            window.resize(resized);
        }
        if let Some(origin) = spec.origin {
            move_window_to(window, origin, cx);
        }
    }
}

/// A sign-in in progress, answering a call once it reaches the redirect.
pub(in crate::browser) struct AuthFlow {
    call: String,
    /// `identity.getAuthToken`, which keeps the token under these.
    scopes: Option<Vec<String>>,
}

struct PageWindowSpec {
    url: String,
    bounds: Bounds<Pixels>,
    display_id: Option<gpui::DisplayId>,
    focus: bool,
    auth: Option<AuthFlow>,
}

pub(in crate::browser) struct PageWindow {
    pub(super) id: i64,
    extension: String,
    pub(super) handle: WindowHandle<ExtensionWindow>,
    page: Entity<Webview>,
    /// A sign-in window, which extensions never see among their windows.
    auth: Option<AuthFlow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PanelKey {
    pub(super) window_id: i64,
    pub(super) tab_id: Option<i64>,
}

pub(in crate::browser) struct SidePanel {
    extension: String,
    page: Entity<Webview>,
    hidden: std::cell::Cell<bool>,
    _events: Subscription,
}

/// Picks which open side panel, if any, should be visible in `window_id` for
/// `active_tab`: a tab-scoped panel on `active_tab` takes precedence over a
/// window-scoped panel, and a window-scoped panel is hidden when disabled for
/// `active_tab`.
fn resolve_visible_panel_key<'a>(
    window_id: i64,
    active_tab: Option<i64>,
    panels: impl IntoIterator<Item = (PanelKey, &'a str)>,
    mut is_enabled_for_tab: impl FnMut(&str, Option<i64>) -> bool,
) -> Option<PanelKey> {
    let mut window_panel: Option<(PanelKey, &'a str)> = None;
    for (key, extension) in panels {
        if key.window_id != window_id {
            continue;
        }
        if active_tab.is_some()
            && key.tab_id == active_tab
            && is_enabled_for_tab(extension, active_tab)
        {
            return Some(key);
        }
        if key.tab_id.is_none() {
            window_panel = Some((key, extension));
        }
    }
    window_panel
        .filter(|(_, extension)| is_enabled_for_tab(extension, active_tab))
        .map(|(key, _)| key)
}

/// Whether an open panel matches `sidePanel.close(options)`.
fn panel_matches_close(
    key: PanelKey,
    panel_extension: &str,
    extension: &str,
    options: &Value,
) -> bool {
    if panel_extension != extension {
        return false;
    }
    let tab_id = options["tabId"].as_i64();
    let window_id = options["windowId"].as_i64();
    tab_id.is_none_or(|id| key.tab_id == Some(id)) && window_id.is_none_or(|id| key.window_id == id)
}

/// Resolves the side panel path for `(extension, tab)` considering per-tab and
/// global `enabled` overrides, per-tab and global `path` overrides, and the
/// manifest default path.
fn resolve_panel_path(
    extension: &str,
    tab: Option<i64>,
    panel_paths: &super::ScopedMap<String>,
    panel_enabled: &super::ScopedMap<bool>,
    default_path: Option<&str>,
) -> Option<String> {
    let enabled = panel_enabled.get(extension, tab).copied().unwrap_or(true);
    if !enabled {
        return None;
    }
    panel_paths
        .get(extension, tab)
        .cloned()
        .or_else(|| default_path.map(str::to_string))
}

fn clamp_to_screen(bounds: Bounds<Pixels>, screen: Bounds<Pixels>) -> Bounds<Pixels> {
    let width = bounds.size.width.min(screen.size.width);
    let height = bounds.size.height.min(screen.size.height);
    let max_x = screen.origin.x + screen.size.width - width;
    let max_y = screen.origin.y + screen.size.height - height;
    Bounds {
        origin: point(
            bounds.origin.x.clamp(screen.origin.x, max_x),
            bounds.origin.y.clamp(screen.origin.y, max_y),
        ),
        size: size(width, height),
    }
}

/// Where a new window goes. What an extension asks for holds as long as it is
/// on some screen: it does not get to place a window where nobody can see it.
fn window_placement(
    data: &Value,
    around: Option<Bounds<Pixels>>,
    screens: &[Bounds<Pixels>],
) -> Bounds<Pixels> {
    let number = |key: &str| data[key].as_f64().map(|number| number as f32);
    let length =
        |key: &str, default: f32| number(key).unwrap_or(default).clamp(WINDOW_MIN, WINDOW_MAX);
    let wanted = size(
        px(length("width", WINDOW_DEFAULT_WIDTH)),
        px(length("height", WINDOW_DEFAULT_HEIGHT)),
    );
    let requested = number("left")
        .zip(number("top"))
        .map(|(left, top)| point(px(left), px(top)))
        .and_then(|origin| {
            screens
                .iter()
                .find(|screen| screen.contains(&origin))
                .map(|screen| (origin, *screen))
        });
    if let Some((origin, screen)) = requested {
        return clamp_to_screen(
            Bounds {
                origin,
                size: wanted,
            },
            screen,
        );
    }
    let origin = around.map_or(point(px(120.), px(120.)), |around| {
        point(
            around.origin.x + (around.size.width - wanted.width) / 2.,
            around.origin.y + (around.size.height - wanted.height) / 2.,
        )
    });
    let bounds = Bounds {
        origin,
        size: wanted,
    };
    let target_screen = screens
        .iter()
        .find(|screen| screen.contains(&origin))
        .or_else(|| {
            around.and_then(|around| {
                let center = around.center();
                screens.iter().find(|screen| screen.contains(&center))
            })
        })
        .or_else(|| screens.first());
    match target_screen {
        Some(&screen) => clamp_to_screen(bounds, screen),
        None => bounds,
    }
}

/// A window's title. There is no address bar, and an extension can point one
/// of these at any site, so for the web the title starts with where it is.
fn window_title(url: &str, title: &str) -> String {
    let site = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .and_then(|rest| rest.split(['/', '?', '#']).next());
    match site {
        Some(site) if title.is_empty() => site.to_string(),
        Some(site) => format!("{site}: {title}"),
        None => title.to_string(),
    }
}

impl Hub {
    pub(super) fn focused_page_window(&self, cx: &App) -> Option<i64> {
        let active = cx.active_window()?.window_id();
        let listed = |window: &&PageWindow| window.auth.is_none();
        self.page_windows
            .iter()
            .filter(listed)
            .find(|window| window.handle.window_id() == active)
            .map(|window| window.id)
    }

    /// A window's one page, as a tab. `None` until it has its id.
    fn page_tab(&self, window: &PageWindow, cx: &App) -> Option<Value> {
        let page = window.page.read(cx);
        Some(super::tab_json(
            *self.tab_ids.get(&page.target_id()?)?,
            0,
            window.id,
            &page.url(),
            &page.title(),
            true,
            false,
            page.is_audio_muted(),
            page.is_loading(),
        ))
    }

    pub(super) fn add_page_windows(&self, snapshot: &mut Snapshot, cx: &App) {
        for window in self
            .page_windows
            .iter()
            .filter(|window| window.auth.is_none())
        {
            let focused = window.id == snapshot.focused;
            snapshot
                .windows
                .push(self.window_info(window.id, "popup", focused));
            snapshot.tabs.extend(self.page_tab(window, cx));
        }
    }

    pub(super) fn page_window_with_tab(&self, tab: i64, cx: &App) -> Option<i64> {
        self.page_windows
            .iter()
            .filter(|window| window.auth.is_none())
            .find(|window| {
                self.page_tab(window, cx)
                    .is_some_and(|known| known["id"] == tab)
            })
            .map(|window| window.id)
    }

    pub(super) fn owns_page_window(&self, window_id: gpui::WindowId) -> bool {
        self.page_windows
            .iter()
            .any(|window| window.auth.is_none() && window.handle.window_id() == window_id)
    }

    pub(super) fn has_in_flight_auth(&self, extension: &str, call_id: &str) -> bool {
        self.page_windows.iter().any(|window| {
            window.extension == extension
                && window
                    .auth
                    .as_ref()
                    .is_some_and(|flow| flow.call == call_id)
        })
    }

    /// A sign-in window is the browser's: no extension's calls can touch one,
    /// or another could steer it to the redirect and take the token.
    pub(super) fn is_sign_in_window(&self, id: i64) -> bool {
        let found = self.page_windows.iter().find(|window| window.id == id);
        found.is_some_and(|window| window.auth.is_some())
    }

    pub(super) fn has_page_window_without_tab_id(&self, cx: &App) -> bool {
        self.page_windows.iter().any(|window| {
            window
                .page
                .read(cx)
                .target_id()
                .is_some_and(|target| !self.tab_ids.contains_key(&target))
        })
    }

    /// A window with its tab, once that has an id.
    pub(super) fn page_window_info(&self, id: i64, extension: &str, cx: &App) -> Option<Value> {
        let window = self.page_windows.iter().find(|window| window.id == id)?;
        let tab = self.tab_seen_by(extension, self.page_tab(window, cx)?);
        let focused = self.focused_page_window(cx) == Some(id);
        let mut info = self.window_info(id, "popup", focused);
        info["tabs"] = json!([tab]);
        Some(info)
    }

    pub(super) fn update_page_window_tab(
        &mut self,
        id: i64,
        url: Option<String>,
        extension: &str,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let window = self
            .page_windows
            .iter()
            .find(|window| window.id == id)
            .ok_or("No window")?;
        if let Some(url) = url {
            window.page.read(cx).load_url(&url);
        }
        let tab = self.page_tab(window, cx).unwrap_or(Value::Null);
        Ok(self.tab_seen_by(extension, tab))
    }

    /// `windows.create`. A popup is a window of its own, which is what wallets
    /// and password managers expect back; anything else is a tab, Orbit having
    /// no notion of a second tab strip for one extension.
    pub(super) fn create_window(
        &mut self,
        extension: &str,
        data: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        let url = match &data["url"] {
            Value::Array(urls) => urls.first().cloned().unwrap_or(Value::Null),
            url => url.clone(),
        };
        if !is_popup(data) {
            return self.create_window_as_tab(extension, &url, cx);
        }
        let url = match url.as_str() {
            Some(url) => access::resolve_url(extension, url)?,
            None => "about:blank".to_string(),
        };
        self.refresh_bounds(cx);
        let focused = self.focused_window(cx);
        let around = focused.and_then(|(id, _)| self.window_bounds.get(&id).copied());
        let display_id = focused.and_then(|(_, handle)| {
            handle
                .update(cx, |_, window, cx| {
                    window.display(cx).map(|display| display.id())
                })
                .ok()
                .flatten()
        });
        let screens: Vec<_> = cx
            .displays()
            .iter()
            .map(|display| display.bounds())
            .collect();
        let bounds = window_placement(data, around, &screens);
        let focus = data["focused"].as_bool() != Some(false);
        let id = self.open_page_window(
            extension,
            PageWindowSpec {
                url,
                bounds,
                display_id,
                focus,
                auth: None,
            },
            cx,
        )?;
        Ok(Outcome::Opened(Waiting::PageWindow(id)))
    }

    fn open_page_window(
        &mut self,
        extension: &str,
        spec: PageWindowSpec,
        cx: &mut Context<Self>,
    ) -> Result<i64, String> {
        let PageWindowSpec {
            url,
            bounds,
            display_id,
            focus,
            auth,
        } = spec;
        // No window goes over a first run, so no sign-in either: turned
        // down, for the extension to ask again once the browser is open.
        if crate::browser::onboarding_under_way() {
            return Err(NOT_YET.into());
        }
        let id = super::next_window_id();
        let hub = cx.weak_entity();
        let owner = extension.to_string();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some(SharedString::from(window_title(&url, ""))),
                ..Default::default()
            }),
            // As for popups: background launches must not take the keyboard.
            focus: focus && !crate::launch_in_background(),
            ..Default::default()
        };
        let page_options = self.page_options(url.clone());
        let mut made = None;
        let handle = cx
            .open_window(options, |window, cx| {
                let page = cx.new(|cx| {
                    Webview::new(
                        window,
                        cx,
                        WebviewOptions {
                            windowed: true,
                            reserved_shortcuts: vec!["secondary-w".to_string()],
                            ..page_options
                        },
                    )
                });
                window.focus(&page.focus_handle(cx), cx);
                made = Some(page.clone());
                cx.new(|cx| ExtensionWindow::new(id, owner, page, hub, window, cx))
            })
            .map_err(|error| error.to_string())?;
        let page = made.ok_or("The window has no page")?;
        self.page_windows.push(PageWindow {
            id,
            extension: extension.to_string(),
            handle,
            page,
            auth,
        });
        Ok(id)
    }

    /// `windows.update`. Applies focus, state, and clamped bounds updates to
    /// both `PageWindow` and `BrowserWindow`.
    pub(super) fn update_window(&mut self, id: i64, info: &Value, cx: &mut Context<Self>) {
        if self.is_sign_in_window(id) {
            return;
        }
        if let Some(window) = self.page_windows.iter().find(|window| window.id == id) {
            let allow_focus = !crate::browser::onboarding_under_way();
            window
                .handle
                .update(cx, |_, window, cx| {
                    apply_window_update(window, info, allow_focus, cx)
                })
                .ok();
        } else if let Some((_, handle)) = self.windows.iter().find(|(window, _)| *window == id) {
            // During a first run no other window comes in front of it.
            let first_run = handle.read(cx).is_ok_and(|this| this.is_onboarding());
            let allow_focus = first_run || !crate::browser::onboarding_under_way();
            handle
                .update(cx, |_, window, cx| {
                    apply_window_update(window, info, allow_focus, cx)
                })
                .ok();
        }
    }

    /// Whether `id` was such a window. Its entry goes when the window does.
    pub(super) fn close_page_window(&mut self, id: i64, cx: &mut Context<Self>) -> bool {
        let Some(window) = self.page_windows.iter().find(|window| window.id == id) else {
            return false;
        };
        let handle = window.handle;
        // Not from inside a callback of that very window.
        cx.defer(move |cx| {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        });
        true
    }

    pub(super) fn close_windows_of(&mut self, extension: &str, cx: &mut Context<Self>) {
        let ids: Vec<_> = self
            .page_windows
            .iter()
            .filter(|window| window.extension == extension)
            .map(|window| window.id)
            .collect();
        for id in ids {
            self.close_page_window(id, cx);
        }
        self.close_panels_of(extension, cx);
    }

    /// The page in a window of ours moved, or changed title.
    fn on_page_window_changed(&mut self, id: i64, url: &str, cx: &mut Context<Self>) {
        let reached = self.page_windows.iter().position(|window| {
            window.id == id
                && window.auth.is_some()
                && identity::is_redirect(&window.extension, url)
        });
        if let Some(index) = reached {
            let mut window = self.page_windows.remove(index);
            if let Some(flow) = window.auth.take() {
                self.finish_sign_in(&window.extension, flow, Some(url), cx);
            }
            let handle = window.handle;
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            });
        }
        self.schedule_sync(cx);
    }

    fn on_page_window_closed(&mut self, id: i64, cx: &mut Context<Self>) {
        if let Some(index) = self.page_windows.iter().position(|window| window.id == id) {
            let window = self.page_windows.remove(index);
            if let Some(flow) = window.auth {
                self.finish_sign_in(&window.extension, flow, None, cx);
            }
        }
        self.window_bounds.remove(&id);
        self.schedule_sync(cx);
    }

    fn finish_sign_in(
        &mut self,
        extension: &str,
        flow: AuthFlow,
        redirect: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        const REFUSED: &str = "The user did not approve access.";
        let result = match (redirect, flow.scopes) {
            (None, _) => Err(REFUSED.to_string()),
            (Some(redirect), None) => Ok(Value::from(redirect)),
            (Some(redirect), Some(scopes)) => match identity::token_in(redirect) {
                Some((token, lifetime)) => {
                    let expires = Instant::now() + Duration::from_secs(lifetime);
                    self.tokens.insert(
                        (extension.to_string(), scopes.clone()),
                        (token.clone(), expires),
                    );
                    Ok(json!({ "token": token, "grantedScopes": scopes }))
                }
                None => Err(REFUSED.to_string()),
            },
        };
        self.reply(extension, &flow.call, result, cx);
    }

    fn open_sign_in(
        &mut self,
        extension: &str,
        call: &str,
        url: String,
        scopes: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        self.refresh_bounds(cx);
        let focused = self.focused_window(cx);
        let around = focused.and_then(|(id, _)| self.window_bounds.get(&id).copied());
        let display_id = focused.and_then(|(_, handle)| {
            handle
                .update(cx, |_, window, cx| {
                    window.display(cx).map(|display| display.id())
                })
                .ok()
                .flatten()
        });
        let flow = AuthFlow {
            call: call.to_string(),
            scopes,
        };
        let bounds = window_placement(&Value::Null, around, &[]);
        self.open_page_window(
            extension,
            PageWindowSpec {
                url,
                bounds,
                display_id,
                focus: true,
                auth: Some(flow),
            },
            cx,
        )?;
        Ok(Outcome::Pending)
    }

    /// `identity.launchWebAuthFlow`. Without `interactive` Chrome tries it out
    /// of sight and fails if it needs the user, which is nearly always, so
    /// that is where Orbit stops.
    pub(super) fn start_web_auth(
        &mut self,
        extension: &str,
        call: &str,
        details: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        let url = details["url"].as_str().ok_or("No URL to sign in at")?;
        let url = access::resolve_url(extension, url)?;
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(format!("Cannot sign in at {url}"));
        }
        if details["interactive"] != true {
            return Err("User interaction required.".into());
        }
        self.open_sign_in(extension, call, url, None, cx)
    }

    /// `identity.getAuthToken`, by way of a Google sign-in.
    pub(super) fn start_auth_token(
        &mut self,
        extension: &str,
        call: &str,
        details: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        let (client, declared) = self
            .extension(extension)
            .and_then(|extension| extension.info.oauth2.clone())
            .ok_or("OAuth2 client id missing from the manifest")?;
        let asked: Option<Vec<String>> = details["scopes"].as_array().map(|scopes| {
            scopes
                .iter()
                .filter_map(|scope| scope.as_str().map(str::to_string))
                .collect()
        });
        let scopes = asked.unwrap_or(declared);
        if scopes.is_empty() {
            return Err("Invalid OAuth2 scopes.".into());
        }
        let key = (extension.to_string(), scopes.clone());
        if let Some((token, expires)) = self.tokens.get(&key) {
            if *expires > Instant::now() {
                let answer = json!({ "token": token, "grantedScopes": scopes });
                return Ok(Outcome::Done(answer));
            }
        }
        if details["interactive"] != true {
            return Err("OAuth2 not granted or revoked.".into());
        }
        let url = identity::google_sign_in(extension, &client, &scopes);
        self.open_sign_in(extension, call, url, Some(scopes), cx)
    }

    /// What a page outside a tab wants opened: a link with a target, or
    /// `window.open`. Goes by the same rules as `tabs.create`.
    pub(super) fn on_extension_page_event(
        &mut self,
        extension: &str,
        event: &WebviewEvent,
        cx: &mut Context<Self>,
    ) {
        let url = match event {
            WebviewEvent::OpenUrl { url, .. } => url,
            WebviewEvent::PopupOpened { popup, url, .. } => {
                Webview::decline(*popup);
                url
            }
            _ => return,
        };
        if let Err(error) = self.create_tab(extension, &json!({ "url": url }), cx) {
            log::warn!("{extension} tried to open a blocked page");
            log::debug!("{extension} tried to open a page: {error}");
        }
    }

    /// `window.close()`, from a page that may be anywhere. `href` tells a side
    /// panel, which has no tab, from the rest.
    pub(super) fn close_page(
        &mut self,
        extension: &str,
        tab: Option<i64>,
        href: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let tab = tab.filter(|id| {
            self.page_window_with_tab(*id, cx).is_some() || self.find_tab(*id, cx).is_some()
        });
        if let Some(tab) = tab {
            self.close_tab(tab, cx);
            return;
        }
        let panel = self.panels.iter().find(|(_, panel)| {
            panel.extension == extension && Some(panel.page.read(cx).url().as_str()) == href
        });
        if let Some(key) = panel.map(|(key, _)| *key) {
            self.close_panel(key, cx);
            return;
        }
        if self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.extension == extension)
        {
            self.close_popup(cx);
        }
    }

    /// The panel page in force for an extension and tab, if any is.
    pub(super) fn panel_path(&self, extension: &str, tab: Option<i64>) -> Option<String> {
        let default_path = self
            .extension(extension)
            .and_then(|ext| ext.info.side_panel.as_deref());
        resolve_panel_path(
            extension,
            tab,
            &self.panel_paths,
            &self.panel_enabled,
            default_path,
        )
    }

    pub(super) fn visible_panel_key(
        &self,
        window_id: i64,
        active_tab: Option<i64>,
    ) -> Option<PanelKey> {
        resolve_visible_panel_key(
            window_id,
            active_tab,
            self.panels
                .iter()
                .map(|(key, panel)| (*key, panel.extension.as_str())),
            |extension, tab| self.panel_path(extension, tab).is_some(),
        )
    }

    pub(super) fn set_panel_options(
        &mut self,
        extension: &str,
        options: &Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let tab = options["tabId"].as_i64();
        let path_changed = if let Some(path) = options["path"].as_str() {
            let page = access::own_page(extension, path)
                .ok_or_else(|| format!("Cannot use {path} as a side panel"))?;
            self.panel_paths.insert(extension, tab, page);
            true
        } else {
            false
        };
        if let Some(enabled) = options["enabled"].as_bool() {
            self.panel_enabled.insert(extension, tab, enabled);
            if !enabled {
                self.close_panels_where(cx, |panel_key, panel| {
                    panel.extension == extension
                        && match tab {
                            Some(id) => panel_key.tab_id == Some(id),
                            None => panel_key.tab_id.is_none(),
                        }
                });
            }
        }
        if path_changed {
            for (panel_key, panel) in &self.panels {
                if panel.extension != extension {
                    continue;
                }
                let applies = match tab {
                    Some(id) => panel_key.tab_id == Some(id),
                    None => true,
                };
                if !applies {
                    continue;
                }
                if let Some(resolved) = self.panel_path(extension, panel_key.tab_id) {
                    if let Some(page) = access::own_page(extension, &resolved) {
                        let url = format!("chrome-extension://{extension}/{page}");
                        let view = panel.page.read(cx);
                        if view.url() != url {
                            view.load_url(&url);
                        }
                    }
                }
            }
        }
        cx.notify();
        Ok(())
    }

    /// `sidePanel.open`: beside the page in the window asked for, or the
    /// focused one. A panel asked for from a window with none goes there too.
    pub(super) fn open_panel(
        &mut self,
        extension: &str,
        details: &Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let tab = details["tabId"].as_i64();
        let path = self
            .panel_path(extension, tab)
            .ok_or("This extension has no side panel")?;
        let page = access::own_page(extension, &path)
            .ok_or_else(|| format!("Cannot use {path} as a side panel"))?;
        let of_tab = tab.and_then(|tab| {
            self.snapshot(cx)
                .tabs
                .iter()
                .find(|known| known["id"] == tab)
                .and_then(|known| known["windowId"].as_i64())
        });
        let wanted = details["windowId"].as_i64().or(of_tab);
        let (window_id, handle) = self
            .windows
            .iter()
            .find(|(id, _)| Some(*id) == wanted)
            .copied()
            .or_else(|| self.focused_window(cx))
            .ok_or("No window")?;
        // Whichever window it names: none beside a first run's welcome page.
        if handle.read(cx).is_ok_and(|this| this.is_onboarding()) {
            return Err(NOT_YET.into());
        }
        let url = format!("chrome-extension://{extension}/{page}");
        let key = PanelKey {
            window_id,
            tab_id: tab,
        };
        if let Some(panel) = self.panels.get(&key) {
            if panel.extension == extension && panel.page.read(cx).url() == url {
                handle
                    .update(cx, |this, _, cx| {
                        this.set_extension_panel_collapsed(false, cx);
                    })
                    .ok();
                cx.notify();
                return Ok(());
            }
        }
        self.close_panel(key, cx);
        let active_tab_in_window = self
            .snapshot(cx)
            .tabs
            .iter()
            .find(|t| t["active"] == true && t["windowId"] == window_id)
            .and_then(|t| t["id"].as_i64());
        let start_hidden = tab.is_some() && tab != active_tab_in_window;
        let page_options = self.page_options(url.clone());
        let view = handle
            .update(cx, |_, window, cx| {
                cx.new(|cx| {
                    Webview::new(
                        window,
                        cx,
                        WebviewOptions {
                            windowed: crate::dev::var("ORBIT_OSR").is_err(),
                            reserved_shortcuts: crate::actions::browser_shortcuts(),
                            corner_radius: PAGE_RADIUS,
                            hidden: start_hidden,
                            ..page_options
                        },
                    )
                })
            })
            .map_err(|error| error.to_string())?;
        let owner = extension.to_string();
        let events = cx.subscribe(&view, move |this, _, event: &WebviewEvent, cx| {
            this.on_extension_page_event(&owner, event, cx)
        });
        self.panels.insert(
            key,
            SidePanel {
                extension: extension.to_string(),
                page: view,
                hidden: std::cell::Cell::new(start_hidden),
                _events: events,
            },
        );
        handle
            .update(cx, |this, _, cx| {
                this.set_extension_panel_collapsed(false, cx);
            })
            .ok();
        let opened = match tab {
            Some(tab_id) => json!([{ "path": page, "windowId": window_id, "tabId": tab_id }]),
            None => json!([{ "path": page, "windowId": window_id }]),
        };
        self.send_event(extension, "sidePanel.onOpened", opened, cx);
        cx.notify();
        Ok(())
    }

    pub(super) fn close_panel(&mut self, key: PanelKey, cx: &mut Context<Self>) {
        if let Some(panel) = self.panels.remove(&key) {
            if !self.panels.keys().any(|k| k.window_id == key.window_id) {
                if let Some((_, handle)) = self
                    .windows
                    .iter()
                    .find(|(id, _)| *id == key.window_id)
                    .copied()
                {
                    cx.defer(move |cx| {
                        handle
                            .update(cx, |this, _, cx| {
                                this.set_extension_panel_collapsed(false, cx);
                            })
                            .ok();
                    });
                }
            }
            let closed = match key.tab_id {
                Some(tab_id) => json!([{ "windowId": key.window_id, "tabId": tab_id }]),
                None => json!([{ "windowId": key.window_id }]),
            };
            self.send_event(&panel.extension, "sidePanel.onClosed", closed, cx);
            cx.notify();
        }
    }

    fn close_panels_where(
        &mut self,
        cx: &mut Context<Self>,
        mut pred: impl FnMut(PanelKey, &SidePanel) -> bool,
    ) {
        let keys: Vec<_> = self
            .panels
            .iter()
            .filter(|(key, panel)| pred(**key, panel))
            .map(|(key, _)| *key)
            .collect();
        for key in keys {
            self.close_panel(key, cx);
        }
    }

    pub(super) fn close_panels_of(&mut self, extension: &str, cx: &mut Context<Self>) {
        self.close_panels_where(cx, |_, panel| panel.extension == extension);
    }

    pub(super) fn close_panel_matching(
        &mut self,
        extension: &str,
        options: &Value,
        cx: &mut Context<Self>,
    ) {
        self.close_panels_where(cx, |key, panel| {
            panel_matches_close(key, &panel.extension, extension, options)
        });
    }

    /// The toolbar's way in: a press opens the panel, and closes it again.
    pub(super) fn toggle_panel_for_tab(
        &mut self,
        extension: &str,
        tab: Option<i64>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some((window_id, handle)) = self.focused_window(cx) {
            if let Some(key) = self.visible_panel_key(window_id, tab) {
                if self
                    .panels
                    .get(&key)
                    .is_some_and(|panel| panel.extension == extension)
                {
                    if handle
                        .read(cx)
                        .is_ok_and(|this| this.extension_panel_collapsed)
                    {
                        handle
                            .update(cx, |this, _, cx| {
                                this.set_extension_panel_collapsed(false, cx);
                            })
                            .ok();
                        return true;
                    }
                    self.close_panel(key, cx);
                    return true;
                }
            }
        }
        if self.panel_path(extension, tab).is_none() {
            return false;
        }
        let details = tab.map_or(Value::Null, |id| json!({ "tabId": id }));
        if let Err(error) = self.open_panel(extension, &details, cx) {
            log::warn!("could not open a side panel: {error}");
        }
        true
    }

    /// `runtime.getContexts` for what Chromium takes for ordinary tabs here:
    /// extensions use it to tell whether their popup or panel is open.
    pub(super) fn page_contexts(&self, extension: &str, cx: &App) -> Vec<Value> {
        let context = |kind: &str, page: &Entity<Webview>, tab_id: i64, window_id: i64| {
            let url = page.read(cx).url();
            let context_id = format!(
                "orbit-{}-{}",
                kind.to_ascii_lowercase(),
                page.entity_id().as_u64()
            );
            json!({
                "contextId": context_id,
                "contextType": kind,
                "documentOrigin": access::origin(&url),
                "documentUrl": url,
                "frameId": 0,
                "incognito": false,
                "tabId": tab_id,
                "windowId": window_id,
            })
        };
        let popup = self
            .popup
            .as_ref()
            .filter(|popup| popup.extension == extension)
            .map(|popup| {
                let window_id = popup
                    .owner_window_id
                    .or_else(|| self.focused_window(cx).map(|(id, _)| id))
                    .unwrap_or(-1);
                context("POPUP", &popup.page, -1, window_id)
            });
        let panels = self
            .panels
            .iter()
            .filter(|(_, panel)| panel.extension == extension)
            .map(|(key, panel)| {
                context(
                    "SIDE_PANEL",
                    &panel.page,
                    key.tab_id.unwrap_or(-1),
                    key.window_id,
                )
            });
        popup.into_iter().chain(panels).collect()
    }
}

/// A page in a plain window of its own. It has the usual title bar, which is
/// what it has instead of an address bar.
pub(in crate::browser) struct ExtensionWindow {
    page: Entity<Webview>,
    _subscriptions: Vec<Subscription>,
}

impl ExtensionWindow {
    fn new(
        id: i64,
        extension: String,
        page: Entity<Webview>,
        hub: WeakEntity<Hub>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (moved, opened, closed) = (hub.clone(), hub.clone(), hub);
        let subscriptions = vec![
            cx.observe_in(&page, window, move |_, page, window, cx| {
                let (url, title) = {
                    let page = page.read(cx);
                    (page.url(), page.title())
                };
                window.set_window_title(&window_title(&url, &title));
                moved
                    .update(cx, |hub, cx| hub.on_page_window_changed(id, &url, cx))
                    .ok();
            }),
            cx.subscribe_in(
                &page,
                window,
                move |_, _, event: &WebviewEvent, window, cx| {
                    if matches!(event, WebviewEvent::CloseRequested) {
                        window.remove_window();
                        return;
                    }
                    opened
                        .update(cx, |hub, cx| {
                            hub.on_extension_page_event(&extension, event, cx)
                        })
                        .ok();
                },
            ),
            cx.on_release(move |_, cx| {
                // After this release: closing can come from inside the hub.
                cx.defer(move |cx| {
                    closed
                        .update(cx, |hub, cx| hub.on_page_window_closed(id, cx))
                        .ok();
                });
            }),
        ];
        Self {
            page,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for ExtensionWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::actions::on_webview_edit_actions(
            div().size_full().on_action(cx.listener(
                |_, _: &crate::actions::CloseTab, window, _| {
                    window.remove_window();
                },
            )),
            self.page.clone(),
        )
        .child(self.page.clone())
    }
}

fn panel_header_button(
    id: &'static str,
    label: &'static str,
    icon_name: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .items_center()
        .justify_center()
        .size(px(22.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|style| style.bg(rgba(colors().glass_hover)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .child(icon(icon_name, rgba(colors().text_dim)))
}

impl BrowserWindow {
    /// The extension panel of this window, right of the page.
    pub(in crate::browser) fn render_extension_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if window.is_window_active() && !self.is_private() && !self.is_agent() {
            super::menus::set_active_menu_profile(&super::profile_key(self.extensions_profile()));
        }
        let handle = window.window_handle().downcast::<BrowserWindow>()?;
        let current_hub = self.space_hub(cx);
        for other_entity in super::all_hubs(cx) {
            if current_hub.as_ref() == Some(&other_entity) {
                continue;
            }
            let other = other_entity.read(cx);
            let Some(&(other_window_id, _)) =
                other.windows.iter().find(|(_, known)| *known == handle)
            else {
                continue;
            };
            for (key, panel) in &other.panels {
                if key.window_id == other_window_id && !panel.hidden.get() {
                    panel.hidden.set(true);
                    panel.page.read(cx).set_hidden(true);
                }
            }
        }
        let hub_entity = current_hub?;
        let hub = hub_entity.read(cx);
        let (window_id, _) = hub.windows.iter().find(|(_, known)| *known == handle)?;
        let window_id = *window_id;
        let active_tab = self.tab_for_badges(hub, cx);
        let visible_key = if self.is_onboarding() {
            None
        } else {
            hub.visible_panel_key(window_id, active_tab)
        };
        for (key, panel) in &hub.panels {
            if key.window_id == window_id {
                let want_hidden =
                    panel_should_hide(*key, visible_key, self.extension_panel_collapsed);
                if panel.hidden.get() != want_hidden {
                    panel.hidden.set(want_hidden);
                    panel.page.read(cx).set_hidden(want_hidden);
                }
            }
        }
        let key = visible_key?;
        let panel = hub.panels.get(&key)?;
        let name = hub
            .extension(&panel.extension)
            .map(|extension| extension.info.name.clone())
            .unwrap_or_default();
        if self.extension_panel_collapsed {
            return Some(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .w(px(PANEL_COLLAPSED_RAIL_WIDTH))
                    .h_full()
                    .py(px(PAGE_MARGIN))
                    .pr(px(PAGE_MARGIN))
                    .child(
                        div()
                            .id("extension-panel-expand")
                            .role(Role::Button)
                            .aria_label(SharedString::from(crate::i18n::tf(
                                || format!("展开 {name}"),
                                || format!("Expand {name}"),
                            )))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(22.))
                            .h(px(64.))
                            .rounded_full()
                            .bg(rgba(colors().glass))
                            .border_1()
                            .border_color(rgba(colors().stroke))
                            .cursor_pointer()
                            .hover(|s| {
                                s.bg(rgba(colors().glass_hover))
                                    .border_color(rgba(ring_active()))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_extension_panel_collapsed(false, cx);
                            }))
                            .child(icon("chevron-left", rgba(colors().text_dim))),
                    )
                    .into_any_element(),
            );
        }
        let max_width = self.extension_panel_max_width(window);
        let effective_width = self.extension_panel_width.clamp(PANEL_MIN_WIDTH, max_width);
        let dragging = self.extension_panel_drag.is_some();
        let divider_line_width = if dragging { 2. } else { 1. };
        let close = {
            let hub = hub_entity.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                hub.update(cx, |hub, cx| hub.close_panel(key, cx));
            }
        };
        Some(
            div()
                .flex()
                .flex_shrink_0()
                .h_full()
                .child(
                    div()
                        .id("extension-panel-resize")
                        .group("extension-panel-resize-handle")
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .w(px(PANEL_DIVIDER_WIDTH))
                        .h_full()
                        .py(px(PAGE_MARGIN))
                        .occlude()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if event.click_count == 2 {
                                    this.extension_panel_drag = None;
                                    this.extension_panel_width = PANEL_DEFAULT_WIDTH;
                                    crate::prefs::set_extension_panel_width(PANEL_DEFAULT_WIDTH);
                                } else {
                                    let current = this.extension_panel_width.clamp(
                                        PANEL_MIN_WIDTH,
                                        this.extension_panel_max_width(window),
                                    );
                                    this.extension_panel_drag =
                                        Some((f32::from(event.position.x), current));
                                }
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .relative()
                                .flex()
                                .items_center()
                                .justify_center()
                                .h_full()
                                .w(px(divider_line_width))
                                .bg(rgba(if dragging {
                                    ring_active()
                                } else {
                                    colors().stroke
                                }))
                                .group_hover("extension-panel-resize-handle", |line| {
                                    line.w(px(2.)).bg(rgba(ring_active()))
                                })
                                .child(
                                    div()
                                        .w(px(4.))
                                        .h(px(36.))
                                        .rounded_full()
                                        .bg(rgba(if dragging {
                                            ring_active()
                                        } else {
                                            colors().stroke
                                        }))
                                        .group_hover("extension-panel-resize-handle", |pill| {
                                            pill.bg(rgba(ring_active()))
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .w(px(effective_width))
                        .h_full()
                        .py(px(PAGE_MARGIN))
                        .pr(px(PAGE_MARGIN))
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_between()
                                .h(px(PANEL_HEADER_HEIGHT))
                                .px_2()
                                .text_sm()
                                .text_color(rgba(colors().text_dim))
                                .child(div().min_w_0().truncate().child(SharedString::from(name)))
                                .child(
                                    div()
                                        .flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(px(2.))
                                        .child(panel_header_button(
                                            "extension-panel-collapse",
                                            crate::i18n::t("收起面板", "Collapse panel"),
                                            "chevron-right",
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.set_extension_panel_collapsed(true, cx);
                                            }),
                                        ))
                                        .child(panel_header_button(
                                            "extension-panel-close",
                                            crate::i18n::t("关闭面板", "Close panel"),
                                            "x",
                                            close,
                                        )),
                                ),
                        )
                        .child(
                            crate::actions::on_webview_edit_actions(
                                div().flex_1().min_h_0(),
                                panel.page.clone(),
                            )
                            .child(panel.page.clone()),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> Bounds<Pixels> {
        Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1600.), px(1000.)),
        }
    }

    #[test]
    fn a_window_goes_where_it_asked_while_that_is_on_a_screen() {
        let data = json!({ "left": 100, "top": 50, "width": 360, "height": 620 });
        let placed = window_placement(&data, None, &[screen()]);
        assert_eq!(placed.origin, point(px(100.), px(50.)));
        assert_eq!(placed.size, size(px(360.), px(620.)));
    }

    #[test]
    fn a_window_cannot_hide_off_every_screen() {
        let around = Bounds {
            origin: point(px(200.), px(100.)),
            size: size(px(1000.), px(800.)),
        };
        let data = json!({ "left": 99999, "top": -99999, "width": 400, "height": 400 });
        let placed = window_placement(&data, Some(around), &[screen()]);
        assert_eq!(placed.origin, point(px(500.), px(300.)));
    }

    #[test]
    fn a_window_is_clamped_to_stay_fully_inside_its_screen() {
        // Requested origin is inside the screen, but width/height would extend
        // past the right and bottom edges.
        let data = json!({ "left": 1400, "top": 800, "width": 400, "height": 400 });
        let placed = window_placement(&data, None, &[screen()]);
        assert_eq!(placed.origin, point(px(1200.), px(600.)));
        assert_eq!(placed.size, size(px(400.), px(400.)));

        // Secondary monitor with non-zero origin.
        let secondary = Bounds {
            origin: point(px(1600.), px(100.)),
            size: size(px(1200.), px(800.)),
        };
        let data = json!({ "left": 2600, "top": 700, "width": 400, "height": 400 });
        let placed = window_placement(&data, None, &[screen(), secondary]);
        assert_eq!(placed.origin, point(px(2400.), px(500.)));
        assert_eq!(placed.size, size(px(400.), px(400.)));

        // Centered fallback near an edge is also clamped inside the screen.
        let around_edge = Bounds {
            origin: point(px(1300.), px(700.)),
            size: size(px(500.), px(500.)),
        };
        let placed = window_placement(
            &json!({ "width": 400, "height": 400 }),
            Some(around_edge),
            &[screen()],
        );
        assert_eq!(placed.origin, point(px(1200.), px(600.)));
    }

    #[test]
    fn a_window_stays_a_usable_size() {
        let tiny = window_placement(&json!({ "width": 1, "height": -5 }), None, &[]);
        assert_eq!(tiny.size, size(px(WINDOW_MIN), px(WINDOW_MIN)));
        let huge = window_placement(&json!({ "width": 1e9, "height": 1e9 }), None, &[]);
        assert_eq!(huge.size, size(px(WINDOW_MAX), px(WINDOW_MAX)));
        let any = window_placement(&Value::Null, None, &[]);
        assert_eq!(
            any.size,
            size(px(WINDOW_DEFAULT_WIDTH), px(WINDOW_DEFAULT_HEIGHT))
        );
    }

    #[test]
    fn a_window_on_the_web_says_which_site_it_shows() {
        assert_eq!(
            window_title("https://evil.example/login", "Sign in to Google"),
            "evil.example: Sign in to Google"
        );
        assert_eq!(window_title("https://a.com/x", ""), "a.com");
        assert_eq!(
            window_title("chrome-extension://abc/notification.html", "MetaMask"),
            "MetaMask"
        );
    }

    #[test]
    fn resolve_panel_path_respects_per_tab_and_global_overrides() {
        let ext = "ext-id";
        let mut paths = super::super::ScopedMap::default();
        let mut enabled = super::super::ScopedMap::default();

        // Default manifest path works when nothing is disabled.
        assert_eq!(
            resolve_panel_path(ext, None, &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("sidepanel.html")
        );
        assert_eq!(
            resolve_panel_path(ext, Some(1), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("sidepanel.html")
        );

        // Global enabled: false disables tab: None and unspecified tabs.
        enabled.insert(ext, None, false);
        assert_eq!(
            resolve_panel_path(ext, None, &paths, &enabled, Some("sidepanel.html")),
            None
        );
        assert_eq!(
            resolve_panel_path(ext, Some(1), &paths, &enabled, Some("sidepanel.html")),
            None
        );

        // Per-tab enabled: true overrides global enabled: false, while other tabs stay disabled.
        enabled.insert(ext, Some(1), true);
        assert_eq!(
            resolve_panel_path(ext, Some(1), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("sidepanel.html")
        );
        assert_eq!(
            resolve_panel_path(ext, Some(2), &paths, &enabled, Some("sidepanel.html")),
            None
        );

        // Per-tab enabled: false overrides global enabled: true.
        enabled.insert(ext, None, true);
        enabled.insert(ext, Some(2), false);
        assert_eq!(
            resolve_panel_path(ext, Some(2), &paths, &enabled, Some("sidepanel.html")),
            None
        );
        assert_eq!(
            resolve_panel_path(ext, Some(3), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("sidepanel.html")
        );

        // Per-tab path overrides global path and manifest default.
        paths.insert(ext, None, "global.html".to_string());
        paths.insert(ext, Some(1), "tab1.html".to_string());
        assert_eq!(
            resolve_panel_path(ext, Some(1), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("tab1.html")
        );
        assert_eq!(
            resolve_panel_path(ext, Some(3), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("global.html")
        );
    }

    #[test]
    fn resolve_visible_panel_key_scopes_panels_to_tabs_and_windows() {
        let tab_a = PanelKey {
            window_id: 1,
            tab_id: Some(10),
        };
        let window_1 = PanelKey {
            window_id: 1,
            tab_id: None,
        };
        let other_window = PanelKey {
            window_id: 2,
            tab_id: Some(20),
        };

        // Tab-scoped panel is shown ONLY on its own tab (hidden on Tab B).
        let panels = [(tab_a, "ext-a"), (other_window, "ext-b")];
        assert_eq!(
            resolve_visible_panel_key(1, Some(10), panels, |_, _| true),
            Some(tab_a)
        );
        assert_eq!(
            resolve_visible_panel_key(1, Some(11), panels, |_, _| true),
            None
        );

        // Falls back to window-scoped panel on tabs without a tab-scoped panel,
        // and prefers tab-scoped over window-scoped on the same tab.
        let both = [
            (window_1, "ext-win"),
            (tab_a, "ext-a"),
            (other_window, "ext-b"),
        ];
        assert_eq!(
            resolve_visible_panel_key(1, Some(10), both, |_, _| true),
            Some(tab_a)
        );
        assert_eq!(
            resolve_visible_panel_key(1, Some(11), both, |_, _| true),
            Some(window_1)
        );

        // Respects disabled tab override on window-scoped panel.
        assert_eq!(
            resolve_visible_panel_key(1, Some(11), both, |ext, tab| {
                !(ext == "ext-win" && tab == Some(11))
            }),
            None
        );

        // Respects global/tab disabled override on tab-scoped panel as well.
        assert_eq!(
            resolve_visible_panel_key(1, Some(10), panels, |ext, _| ext != "ext-a"),
            None
        );

        // Ignores panels from other windows.
        assert_eq!(
            resolve_visible_panel_key(1, Some(20), panels, |_, _| true),
            None
        );
        assert_eq!(
            resolve_visible_panel_key(2, Some(20), panels, |_, _| true),
            Some(other_window)
        );
    }

    #[test]
    fn panel_matches_close_respects_tab_window_and_unspecified_options() {
        let tab_panel = PanelKey {
            window_id: 1,
            tab_id: Some(10),
        };
        let win_panel = PanelKey {
            window_id: 1,
            tab_id: None,
        };
        let other_win_panel = PanelKey {
            window_id: 2,
            tab_id: Some(20),
        };

        // Different extension never matches.
        assert!(!panel_matches_close(
            tab_panel,
            "other-ext",
            "ext-a",
            &json!({})
        ));

        // Unspecified options close all panels of the extension.
        assert!(panel_matches_close(tab_panel, "ext-a", "ext-a", &json!({})));
        assert!(panel_matches_close(win_panel, "ext-a", "ext-a", &json!({})));
        assert!(panel_matches_close(
            other_win_panel,
            "ext-a",
            "ext-a",
            &Value::Null
        ));

        // tabId filters to that exact tab.
        let by_tab = json!({ "tabId": 10 });
        assert!(panel_matches_close(tab_panel, "ext-a", "ext-a", &by_tab));
        assert!(!panel_matches_close(win_panel, "ext-a", "ext-a", &by_tab));
        assert!(!panel_matches_close(
            other_win_panel,
            "ext-a",
            "ext-a",
            &by_tab
        ));

        // windowId filters to that window.
        let by_window = json!({ "windowId": 1 });
        assert!(panel_matches_close(tab_panel, "ext-a", "ext-a", &by_window));
        assert!(panel_matches_close(win_panel, "ext-a", "ext-a", &by_window));
        assert!(!panel_matches_close(
            other_win_panel,
            "ext-a",
            "ext-a",
            &by_window
        ));

        // Both tabId and windowId must match together.
        let by_both = json!({ "windowId": 1, "tabId": 10 });
        assert!(panel_matches_close(tab_panel, "ext-a", "ext-a", &by_both));
        assert!(!panel_matches_close(win_panel, "ext-a", "ext-a", &by_both));
        assert!(!panel_matches_close(
            other_win_panel,
            "ext-a",
            "ext-a",
            &json!({ "windowId": 1, "tabId": 20 })
        ));
    }

    #[test]
    fn extension_panel_width_bounds_and_drag_math() {
        // Normal 1440px window without docked sidebar allows up to PANEL_MAX_WIDTH.
        assert_eq!(extension_panel_max_width(1440., 0.), PANEL_MAX_WIDTH);
        // With a 260px docked sidebar on a 1200px window: 1200 - 260 - 400 - 8 - 10 = 522.
        assert_eq!(extension_panel_max_width(1200., 260.), 522.);
        // Very narrow window clamps cleanly to PANEL_MIN_WIDTH.
        assert_eq!(extension_panel_max_width(700., 260.), PANEL_MIN_WIDTH);

        // Dragging left (smaller x) widens; dragging right (larger x) narrows.
        assert_eq!(extension_panel_drag_width(800., 360., 700., 600.), 460.);
        assert_eq!(extension_panel_drag_width(800., 360., 850., 600.), 310.);
        // Clamps to [PANEL_MIN_WIDTH, max_width].
        assert_eq!(
            extension_panel_drag_width(800., 360., 1200., 600.),
            PANEL_MIN_WIDTH
        );
        assert_eq!(extension_panel_drag_width(800., 360., 200., 522.), 522.);
    }

    #[test]
    fn panel_should_hide_respects_collapsed_and_visibility() {
        let active = PanelKey {
            window_id: 1,
            tab_id: Some(10),
        };
        let inactive = PanelKey {
            window_id: 1,
            tab_id: Some(20),
        };

        assert!(!panel_should_hide(active, Some(active), false));
        assert!(panel_should_hide(active, Some(active), true));
        assert!(panel_should_hide(inactive, Some(active), false));
        assert!(panel_should_hide(inactive, Some(active), true));
        assert!(panel_should_hide(active, None, false));
        assert!(panel_should_hide(active, None, true));
    }
}
