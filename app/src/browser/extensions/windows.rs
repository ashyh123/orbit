//! Extension pages that are not tabs: windows of their own, sign-in windows,
//! and side panels. Wallets lean on the first: a signing request is a small
//! window, and closing it means no.

use gpui::{
    div, point, prelude::*, px, size, App, Bounds, Context, Entity, Focusable, Pixels, Render,
    SharedString, Subscription, TitlebarOptions, WeakEntity, Window, WindowBounds, WindowHandle,
    WindowOptions,
};
use gpui_cef::{Webview, WebviewEvent, WebviewOptions};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

use super::{Hub, Outcome, Snapshot, Waiting};
use crate::extensions::{access, identity};

/// What an extension is told when it asks for something a first run has no
/// room for: a window, popup or panel over the welcome page.
pub(super) const NOT_YET: &str = "The browser isn't open yet";

/// Whether `windows.create` asks for a window of its own: see `create_window`.
pub(super) fn is_popup(data: &Value) -> bool {
    matches!(data["type"].as_str(), Some("popup" | "panel"))
}

pub(super) const WINDOW_DEFAULT_WIDTH: f32 = 480.;
pub(super) const WINDOW_DEFAULT_HEIGHT: f32 = 640.;
pub(super) const WINDOW_MIN: f32 = 200.;
pub(super) const WINDOW_MAX: f32 = 4000.;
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

pub(super) fn clamp_to_screen(bounds: Bounds<Pixels>, screen: Bounds<Pixels>) -> Bounds<Pixels> {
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
pub(super) fn window_placement(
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
pub(super) fn window_title(url: &str, title: &str) -> String {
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
