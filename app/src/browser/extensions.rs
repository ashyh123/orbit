//! Extensions at runtime: the row of buttons, their popups, the install
//! prompts, and the browser's end of the bridge (see `crate::extensions` and
//! `extensions/shim.js`).
//!
//! There is a [`Hub`] per profile in use, since each space with a profile of
//! its own has its own extensions, as in Arc: Chromium runs a separate copy of
//! each in every profile, with its own data, and a hub sees every window but
//! only its own profile's tabs. Each extension a profile has gets a hidden host
//! page there, which the hub hears through its console and answers by running
//! script. Tab events are not raised where things
//! happen: the hub compares what tabs look like after each change to any
//! window, so nothing else in the browser has to know about extensions.
//!
//! Everything arriving here is hostile input: see `extensions/SECURITY.md`.

mod install_prompt;
mod menus;
mod popover;
mod store_page;
mod updates;
mod windows;
pub(super) use popover::ExtensionsPopover;
pub(super) use windows::{
    extension_panel_drag_width, extension_panel_max_width, PANEL_DEFAULT_WIDTH, PANEL_MAX_WIDTH,
    PANEL_MIN_WIDTH,
};

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use gpui::{
    div, img, point, prelude::*, px, rgba, size, AnyElement, App, Bounds, Context, DisplayId,
    Entity, FocusHandle, Focusable, FontWeight, Global, Keystroke, MouseButton, Pixels,
    RenderImage, Role, SharedString, Size, Subscription, Task, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowId, WindowKind, WindowOptions,
};
use gpui_cef::{Webview, WebviewEvent, WebviewOptions};
use serde_json::{json, Value};

use self::{
    menus::update_menus,
    windows::{PageWindow, PanelKey, SidePanel},
};
use super::{BrowserWindow, SIDEBAR_PAD_X};
use crate::{
    extensions::{
        self,
        access::{self, Access},
        commands::Command,
        Info, Staged,
    },
    style::*,
};

pub(super) use self::menus::context_menu_items;
pub(super) use self::store_page::{StorePages, PREFIX as STORE_PREFIX};

/// What the popup's size reports start with, among its messages.
const POPUP_SIZE_PREFIX: &str = "orbit-popup-size:";
/// How long a popup stays hidden waiting to hear its size.
const POPUP_SHOW_ANYWAY: Duration = Duration::from_millis(600);
/// The limits Chrome holds extension popups to.
const POPUP_MIN: f32 = 25.;
const POPUP_MAX_WIDTH: f32 = 800.;
const POPUP_MAX_HEIGHT: f32 = 600.;
/// A click on the button of an open popup first closes it by taking focus;
/// for this long afterwards the click is not read as asking for it again.
const POPUP_REOPEN_GUARD: Duration = Duration::from_millis(300);
/// How long tab changes gather before extensions hear of them.
const SYNC_DELAY: Duration = Duration::from_millis(50);
/// `windows.create` opens a tab. Its made-up window id is the tab's id plus
/// this, so `windows.remove` can tell it from a real window.
const TAB_WINDOW_BASE: i64 = 1 << 40;
/// How soon to ask again for a page's tab id.
const TAB_ID_RETRY: Duration = Duration::from_millis(100);
/// How long a call waits for its new tab before giving up on it.
const LATER_LIMIT: Duration = Duration::from_secs(30);
/// Longer than any id the shim makes. It comes back to the extension in a
/// script, and need not be large to do so.
const MAX_CALL_ID: usize = 128;
/// What a badge can show: Chrome stops at about this many characters too.
const MAX_BADGE: usize = 4;

/// Margin kept between an extension popup and the display's work area edges.
const POPUP_MARGIN: f32 = 8.;
/// Minimum usable height before a bottom-clamped popup shifts upward.
const POPUP_MIN_USABLE_HEIGHT: f32 = 160.;

/// Anchor and work-area context for positioning an extension popup in GPUI
/// display-relative coordinates.
#[derive(Clone, Copy, Debug)]
pub(in crate::browser) struct PopupAnchor {
    pub(in crate::browser) anchor_x: Pixels,
    pub(in crate::browser) anchor_y: Pixels,
    pub(in crate::browser) align_right: bool,
    pub(in crate::browser) display_id: Option<DisplayId>,
    pub(in crate::browser) work_area: Bounds<Pixels>,
}

impl PopupAnchor {
    pub(in crate::browser) fn for_window(
        window: &Window,
        cx: &App,
        anchor_x: Pixels,
        anchor_y: Pixels,
        align_right: bool,
    ) -> Self {
        let display = window.display(cx);
        let display_id = display.as_ref().map(|d| d.id());
        let work_area = display
            .as_ref()
            .map(|d| {
                if window.is_fullscreen() {
                    d.bounds()
                } else {
                    d.visible_bounds()
                }
            })
            .unwrap_or_else(|| window.bounds());
        Self {
            anchor_x,
            anchor_y,
            align_right,
            display_id,
            work_area,
        }
    }
}

/// Computes display-relative popup bounds clamped to `anchor.work_area`.
pub(in crate::browser) fn compute_popup_bounds(
    anchor: PopupAnchor,
    content_size: Size<Pixels>,
) -> Bounds<Pixels> {
    let wa_left = f32::from(anchor.work_area.origin.x);
    let wa_top = f32::from(anchor.work_area.origin.y);
    let wa_width = f32::from(anchor.work_area.size.width);
    let wa_height = f32::from(anchor.work_area.size.height);
    let wa_right = wa_left + wa_width;
    let wa_bottom = wa_top + wa_height;

    let raw_w = f32::from(content_size.width);
    let raw_h = f32::from(content_size.height);
    let raw_w = if raw_w.is_finite() { raw_w } else { POPUP_MIN };
    let raw_h = if raw_h.is_finite() { raw_h } else { POPUP_MIN };

    let max_w = POPUP_MAX_WIDTH.min((wa_width - 2. * POPUP_MARGIN).max(POPUP_MIN));
    let width = raw_w.clamp(POPUP_MIN, max_w);

    let avail_h = (wa_height - 2. * POPUP_MARGIN).max(POPUP_MIN);
    let max_h = POPUP_MAX_HEIGHT.min(avail_h);
    let mut height = raw_h.clamp(POPUP_MIN, max_h);

    let raw_x = if anchor.align_right {
        f32::from(anchor.anchor_x) - width
    } else {
        f32::from(anchor.anchor_x)
    };
    let min_x = wa_left + POPUP_MARGIN;
    let max_x = (wa_right - POPUP_MARGIN - width).max(min_x);
    let x = raw_x.clamp(min_x, max_x);

    let min_y = wa_top + POPUP_MARGIN;
    let mut y = f32::from(anchor.anchor_y).max(min_y);
    let remaining = wa_bottom - POPUP_MARGIN - y;
    if remaining < height {
        if remaining >= POPUP_MIN_USABLE_HEIGHT {
            height = remaining.max(POPUP_MIN);
        } else {
            let desired = height.min(avail_h);
            let min_usable = POPUP_MIN_USABLE_HEIGHT.min(desired);
            y = (wa_bottom - POPUP_MARGIN - desired).max(min_y);
            let new_remaining = (wa_bottom - POPUP_MARGIN - y).max(POPUP_MIN);
            height = height.min(new_remaining).max(min_usable.min(new_remaining));
        }
    }

    Bounds {
        origin: point(px(x), px(y)),
        size: size(px(width), px(height)),
    }
}

/// Reports the page's natural size whenever it changes. Popups have no size
/// of their own: Chrome shrinks them to their content.
const POPUP_SIZE_SCRIPT: &str = r#"if (!window.__orbitSized) {
  window.__orbitSized = true;
  const root = document.documentElement;
  const style = document.createElement('style');
  style.textContent = 'html { width: fit-content; height: fit-content; }';
  root.append(style);
  const report = () => {
    const { width, height } = root.getBoundingClientRect();
    console.debug('gpui-cef:message:orbit-popup-size:' + JSON.stringify([Math.ceil(width), Math.ceil(height)]));
  };
  const observer = new ResizeObserver(report);
  observer.observe(root);
  if (document.body) {
    observer.observe(document.body);
  } else {
    window.addEventListener('DOMContentLoaded', () => {
      if (document.body) observer.observe(document.body);
      report();
    }, { once: true });
  }
  report();
}"#;

struct Extension {
    id: String,
    info: Info,
    /// Stays open as long as the extension is loaded.
    host: Entity<Webview>,
    /// Set when the host page crashes so re-enable can reload it.
    host_broken: bool,
    _subscriptions: [Subscription; 2],
}

/// An extension turned off: it has no host page, and takes no calls.
struct Disabled {
    /// `None` if it has stayed off since launch, so Chromium never loaded it.
    id: Option<String>,
    info: Info,
}

pub(super) struct Badge {
    pub(super) text: String,
    pub(super) color: u32,
}

/// How many times Chromium is asked which extensions it loaded at launch
/// before giving up. Each try waits ten seconds for its answer.
const LIST_ATTEMPTS: u32 = 6;

impl Default for Badge {
    fn default() -> Self {
        Self {
            text: String::new(),
            color: 0xd1_3b_3b_ff,
        }
    }
}

/// An install in progress, shown as a strip above the page. There is one at
/// most, so its size does not matter.
#[allow(clippy::large_enum_variant)]
enum Offer {
    Fetching,
    Ready {
        items: Vec<Staged>,
        /// What could not come along, and why.
        skipped: Vec<String>,
    },
    /// A new version that can do more than the one installed.
    Update {
        item: Staged,
        gained: Vec<String>,
    },
    Failed(String),
}

struct OpenPopup {
    extension: String,
    window: WindowHandle<PopupWindow>,
    page: Entity<Webview>,
    owner_window_id: Option<i64>,
}

fn popup_matches_window(current: Option<WindowId>, window_id: WindowId) -> bool {
    current == Some(window_id)
}

/// Tabs and windows as extensions see them.
#[derive(Default, Clone, PartialEq)]
struct Snapshot {
    tabs: Vec<Value>,
    windows: Vec<Value>,
    focused: i64,
}

type TabIds = HashMap<String, i64>;

/// What a [`Later`] is waiting to have an id.
enum Waiting {
    Tab {
        tab: u64,
        window: WindowHandle<BrowserWindow>,
        window_id: i64,
        /// `windows.create`: the answer is a window around the tab.
        as_window: bool,
    },
    /// A window of its own, by its window id.
    PageWindow(i64),
}

/// A call that opened a page, to be answered once the page has its id.
struct Later {
    extension: String,
    call: String,
    waiting: Waiting,
    asked: Instant,
}

/// What a call came to.
enum Outcome {
    Done(Value),
    /// A page was opened; see [`Later`].
    Opened(Waiting),
    /// Something else will answer: see [`Hub::reply`].
    Pending,
}

/// A call as an extension's host page passes it on.
#[derive(Debug, PartialEq, Clone)]
struct Call {
    id: String,
    method: String,
    args: Vec<Value>,
}

/// Reads a call, which is whatever the extension chose to send.
fn parse_call(message: &str) -> Option<Call> {
    let call = serde_json::from_str::<Value>(message).ok()?;
    let id = call["id"].as_str().filter(|id| id.len() <= MAX_CALL_ID)?;
    Some(Call {
        id: id.to_string(),
        method: call["method"].as_str()?.to_string(),
        args: call["args"].as_array().cloned().unwrap_or_default(),
    })
}

/// Per-extension values that can be overridden per tab (`Some(tab_id)`) or
/// set extension-wide (`None`).
#[derive(Clone)]
pub(super) struct ScopedMap<T>(HashMap<(String, Option<i64>), T>);

impl<T> Default for ScopedMap<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T> ScopedMap<T> {
    pub(super) fn get(&self, ext: &str, tab: Option<i64>) -> Option<&T> {
        let key = |t| (ext.to_string(), t);
        tab.and_then(|t| self.0.get(&key(Some(t))))
            .or_else(|| self.0.get(&key(None)))
    }

    pub(super) fn insert(&mut self, ext: &str, tab: Option<i64>, val: T) {
        self.0.insert((ext.to_string(), tab), val);
    }

    pub(super) fn entry(
        &mut self,
        ext: &str,
        tab: Option<i64>,
    ) -> std::collections::hash_map::Entry<'_, (String, Option<i64>), T> {
        self.0.entry((ext.to_string(), tab))
    }

    pub(super) fn remove_extension(&mut self, ext: &str) {
        self.0.retain(|(owner, _), _| owner != ext);
    }

    pub(super) fn retain_live_tabs(&mut self, live: impl Fn(&Option<i64>) -> bool) {
        self.0.retain(|(_, tab), _| live(tab));
    }
}

pub(super) fn popup_window_options(window: &Window, focus: bool, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(window.bounds())),
        titlebar: None,
        focus,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: window.display(cx).map(|display| display.id()),
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

pub(super) fn attach_popup<T: 'static>(
    focus: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<T>,
    on_deactivate: impl Fn(&mut T, &mut Context<T>) + 'static,
) -> Subscription {
    window.focus(focus, cx);
    cx.observe_window_activation(window, move |this, window, cx| {
        if !window.is_window_active() {
            on_deactivate(this, cx);
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn tab_json(
    id: i64,
    index: usize,
    window_id: i64,
    url: &str,
    title: &str,
    active: bool,
    pinned: bool,
    muted: bool,
    loading: bool,
) -> Value {
    json!({
        "id": id,
        "index": index,
        "windowId": window_id,
        "url": url,
        "title": title,
        "active": active,
        "highlighted": active,
        "selected": active,
        "pinned": pinned,
        "audible": false,
        "mutedInfo": { "muted": muted },
        "status": if loading { "loading" } else { "complete" },
        "incognito": false,
        "discarded": false,
        "autoDiscardable": true,
        "groupId": -1,
    })
}

#[derive(Default)]
pub(crate) struct Hub {
    /// The profile this hub is for: `None` for the main one.
    profile: Option<String>,
    /// Its key among [`extensions::Members`].
    key: String,
    /// Extensions to turn on or off in this profile, in order, once Orbit's
    /// own extension's page is up to do it: Chromium loads every extension
    /// into every profile, and a change asked for earlier would be lost.
    pending: Vec<(String, bool)>,
    core_ready: bool,
    /// What was added here that only a restart starts: Chromium adds an
    /// extension to a profile other than the main one only as it launches.
    needs_restart: Vec<String>,
    /// The ones turned on.
    extensions: Vec<Extension>,
    disabled: Vec<Disabled>,
    windows: Vec<(i64, WindowHandle<BrowserWindow>)>,
    seen: Snapshot,
    badges: ScopedMap<Badge>,
    icons: HashMap<String, Arc<RenderImage>>,
    tab_icons: HashMap<(String, u64), Arc<RenderImage>>,
    popup_pages: ScopedMap<String>,
    popup: Option<OpenPopup>,
    /// Which extension's popup last closed, and when.
    popup_closed: Option<(String, Instant)>,
    offer: Option<Offer>,
    /// The extension a store page's button asked for, while its offer is up:
    /// the page and its prompt speak for it, not the strip.
    store_request: Option<String>,
    /// Folders of accepted extensions still being put in place.
    installing: Vec<String>,
    sync: Option<Task<()>>,
    /// Orbit's own extension's host page, which says what each page's tab id
    /// is, and what it has said: tab ids by DevTools target.
    core: Option<(Entity<Webview>, [Subscription; 2])>,
    tab_ids: TabIds,
    /// Calls waiting for a new tab's id.
    later: Vec<Later>,
    /// Calls that open something a first run has no room for, made while one
    /// was under way: made again once it is done. See `after_onboarding`.
    held: Vec<(String, Call, Instant)>,
    /// Tabs each extension has been pressed on, and the site each was on: what
    /// activeTab grants. Gone once the tab leaves that site.
    active_tabs: HashMap<String, HashMap<i64, String>>,
    page_windows: Vec<PageWindow>,
    /// By window and optional tab id. A window shows one panel at a time.
    panels: HashMap<PanelKey, SidePanel>,
    panel_paths: ScopedMap<String>,
    panel_enabled: ScopedMap<bool>,
    panel_on_click: HashSet<String>,
    /// As of the last sync: reading a window's bounds takes the whole app.
    window_bounds: HashMap<i64, Bounds<Pixels>>,
    shortcuts: Vec<(Keystroke, String, Command)>,
    /// What `identity.getAuthToken` has, by extension and scopes.
    tokens: HashMap<(String, Vec<String>), (String, Instant)>,
    checking_updates: bool,
    update_note: Option<String>,
    /// Folders of what is pinned beside the address.
    pinned: Vec<String>,
    /// Per-window observer subscriptions, dropped when a closed window is pruned.
    window_observers: HashMap<i64, Subscription>,
    _observers: Vec<Subscription>,
}

/// The hubs, by profile key, the main profile's first.
struct Hubs(Vec<(String, Entity<Hub>)>);
impl Global for Hubs {}

/// What Chromium loaded at launch: extension ids by folder. Chromium loads
/// these into every profile, as each opens, and nothing else into any but the
/// main one.
struct Launched(Vec<(String, PathBuf)>);
impl Global for Launched {}

/// Orbit's own extension's hidden page.
struct CoreHost(Entity<Webview>);
impl Global for CoreHost {}

/// Runs a script in Orbit's own extension's hidden page, if it is up.
pub(crate) fn eval_in_core(script: &str, cx: &App) {
    if let Some(core) = cx.try_global::<CoreHost>() {
        core.0.read(cx).eval(script);
    }
}

/// Runs a script in the hidden page Orbit's own extension has in a profile,
/// named by its key, and says whether that page was up to run it.
pub(crate) fn eval_in_core_of(profile: &str, script: &str, cx: &App) -> bool {
    let Some(hubs) = cx.try_global::<Hubs>() else {
        return false;
    };
    let hub = hubs.0.iter().find(|(key, _)| key == profile);
    let Some(hub) = hub.map(|(_, hub)| hub.read(cx)) else {
        return false;
    };
    match hub.core.as_ref().filter(|_| hub.core_ready) {
        Some((core, _)) => {
            core.read(cx).eval(script);
            true
        }
        None => false,
    }
}

/// The main profile's hub.
fn hub(cx: &App) -> Option<Entity<Hub>> {
    hub_for(None, cx)
}

/// A profile's key among [`extensions::Members`], and among the copies of
/// history.
pub(crate) fn profile_key(profile: Option<&str>) -> String {
    profile.map_or_else(
        || extensions::MAIN_PROFILE.to_string(),
        super::profiles::folder_name,
    )
}

/// Adds extensions from the Web Store by id to the main profile, as moving in
/// from another browser does. `None` until the main profile's hub has started.
pub(super) fn import_from_store(
    ids: Vec<String>,
    cx: &mut App,
) -> Option<Task<(usize, Vec<String>)>> {
    let hub = hub(cx)?;
    Some(hub.update(cx, |hub, cx| hub.import_from_store(ids, cx)))
}

/// The hub of a profile key, if it has started.
fn hub_for_key(key: &str, cx: &App) -> Option<Entity<Hub>> {
    let hubs = cx.try_global::<Hubs>()?;
    hubs.0
        .iter()
        .find(|(known, _)| known == key)
        .map(|(_, hub)| hub.clone())
}

/// The hub of a profile, if it has started.
fn hub_for(profile: Option<&str>, cx: &App) -> Option<Entity<Hub>> {
    hub_for_key(&profile_key(profile), cx)
}

/// Closes any extension's popup: it was about the tab that was in front.
pub(super) fn close_popups(cx: &mut App) {
    for hub in all_hubs(cx) {
        hub.update(cx, |hub, cx| hub.close_popup(cx));
    }
}

/// A new window id for extensions, the same whichever hub hands it out.
fn next_window_id() -> i64 {
    static NEXT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The id Chromium gave a folder at launch, if it loaded it then.
fn launched_id(dir: &Path, cx: &App) -> Option<String> {
    let launched = cx.try_global::<Launched>()?;
    launched
        .0
        .iter()
        .find(|(_, path)| same_path(path, dir))
        .map(|(id, _)| id.clone())
}

/// Quits, saving the session as Quit does, and opens Orbit again once this
/// process has gone: Chromium adds extensions to a profile other than the
/// main one only as it launches.
fn relaunch(cx: &mut App) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    // The app bundle when there is one, so it opens as an app.
    let bundle = exe
        .ancestors()
        .find(|path| path.extension().is_some_and(|ext| ext == "app"))
        .map(Path::to_path_buf);
    let target = bundle.as_ref().unwrap_or(&exe);
    let open = if bundle.is_some() { "open" } else { "exec" };
    let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; $2 \"$3\"";
    let spawned = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg("orbit-relaunch")
        .arg(std::process::id().to_string())
        .arg(open)
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Err(error) = spawned {
        log::error!("could not restart: {error}");
        return;
    }
    cx.defer(|cx| {
        super::finish_session(cx);
        cx.quit();
    });
}

/// How long an extension waits for a call held for after a first run, as
/// `HELD` in shim.js: a little less, so none opens once it has given up.
const HELD_LIMIT: Duration = Duration::from_secs(29 * 60);

/// Starts a host page again whose process ended: without it, its extension,
/// or for Orbit's own all of Orbit's pages, can no longer say anything.
fn restart_host(host: &Entity<Webview>, cx: &App) {
    log::warn!("an extension's host page stopped: starting it again");
    host.read(cx).reload();
}

/// A first run's window went without the run being done, as when quitting:
/// what extensions asked for meanwhile is turned down rather than opened.
pub(super) fn drop_held(cx: &mut App) {
    for hub in all_hubs(cx) {
        hub.update(cx, |hub, cx| {
            for (extension, call, _) in std::mem::take(&mut hub.held) {
                hub.reply(&extension, &call.id, Err(windows::NOT_YET.into()), cx);
            }
        });
    }
}

/// A first run is done: what extensions asked for meanwhile can open now.
pub(super) fn after_onboarding(cx: &mut App) {
    for hub in all_hubs(cx) {
        hub.update(cx, |hub, cx| {
            for (extension, call, asked) in std::mem::take(&mut hub.held) {
                // The extension stopped waiting for it long ago: see `HELD`
                // in shim.js. Opened now, it would be nobody's.
                if asked.elapsed() > HELD_LIMIT {
                    continue;
                }
                hub.run_and_answer(&extension, &call, cx);
            }
        });
    }
}

fn all_hubs(cx: &App) -> Vec<Entity<Hub>> {
    cx.try_global::<Hubs>()
        .map(|hubs| hubs.0.iter().map(|(_, hub)| hub.clone()).collect())
        .unwrap_or_default()
}

impl Hub {
    /// Hooks a new browser window up to every hub, and starts the main
    /// profile's hub with the first one.
    fn attach(profile: Option<String>, window: &mut Window, cx: &mut Context<BrowserWindow>) {
        let browser = cx.entity();
        let Some(handle) = window.window_handle().downcast::<BrowserWindow>() else {
            return;
        };
        if hub(cx).is_none() {
            {
                let hub = cx.new(|_| Hub {
                    key: extensions::MAIN_PROFILE.to_string(),
                    ..Hub::default()
                });
                cx.set_global(Hubs(vec![(
                    extensions::MAIN_PROFILE.to_string(),
                    hub.clone(),
                )]));
                hub.update(cx, |hub, cx| {
                    hub.pinned = extensions::pinned();
                    hub.listen_for_shortcuts(cx);
                    hub.schedule_updates(cx);
                    hub.load_installed(cx);
                });
            }
        }
        // One number for the window, whichever hub an extension asks.
        let id = next_window_id();
        cx.observe_window_activation(window, |this, window, _cx| {
            if window.is_window_active() && !this.is_private() && !this.is_agent() {
                menus::set_active_menu_profile(&profile_key(this.extensions_profile()));
            }
        })
        .detach();
        cx.on_release(move |_, cx| {
            cx.defer(move |cx| {
                for hub in all_hubs(cx) {
                    hub.update(cx, |hub, cx| hub.prune_windows(cx));
                }
            });
        })
        .detach();
        for hub in all_hubs(cx) {
            cx.observe(&hub, |this, _, cx| {
                this.sync_store_buttons(cx);
                cx.notify();
            })
            .detach();
            hub.update(cx, |hub, cx| {
                hub.windows.push((id, handle));
                let observer = cx.observe(&browser, |hub, _, cx| hub.schedule_sync(cx));
                hub.window_observers.insert(id, observer);
            });
        }
        // The space it opens on may be on a profile of its own.
        if let Some(profile) = profile {
            cx.defer(move |cx| Hub::start_for(&profile, cx));
        }
    }

    /// Starts a profile's hub, the first time a space on that profile shows.
    /// Its pages can only open once the profile has loaded.
    fn start_for(profile: &str, cx: &mut App) {
        if hub_for(Some(profile), cx).is_some() {
            return;
        }
        let Some(main) = hub(cx) else { return };
        let (windows, pinned) = {
            let main = main.read(cx);
            let live_windows: Vec<_> = main
                .windows
                .iter()
                .copied()
                .filter(|(_, handle)| handle.read(cx).is_ok())
                .collect();
            (live_windows, main.pinned.clone())
        };
        let key = profile_key(Some(profile));
        let hub = cx.new(|_| Hub {
            profile: Some(profile.to_string()),
            key: key.clone(),
            windows: windows.clone(),
            pinned,
            ..Hub::default()
        });
        if let Some(hubs) = cx.try_global::<Hubs>().map(|hubs| hubs.0.clone()) {
            let mut hubs = hubs;
            hubs.push((key, hub.clone()));
            cx.set_global(Hubs(hubs));
        }
        for &(window_id, handle) in &windows {
            let hub = hub.clone();
            handle
                .update(cx, |_, _, cx| {
                    let browser = cx.entity();
                    cx.observe(&hub, |this, _, cx| {
                        this.sync_store_buttons(cx);
                        cx.notify();
                    })
                    .detach();
                    hub.update(cx, |hub, cx| {
                        let observer = cx.observe(&browser, |hub, _, cx| hub.schedule_sync(cx));
                        hub.window_observers.insert(window_id, observer);
                    });
                })
                .ok();
        }
        let path = super::profiles::folder(profile);
        hub.update(cx, |_, cx| {
            cx.spawn(async move |this, cx| {
                // Until the profile has loaded, and the main hub has heard what
                // Chromium loaded at launch.
                loop {
                    let ready = this
                        .update(cx, |_, cx| {
                            let launched = cx.has_global::<Launched>();
                            launched && path.as_deref().is_none_or(gpui_cef::profile_ready)
                        })
                        .unwrap_or(true);
                    if ready {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                }
                this.update(cx, |this, cx| this.load_for_profile(cx)).ok();
            })
            .detach();
        });
    }

    /// Where this hub's pages open: its profile.
    fn page_options(&self, url: String) -> WebviewOptions {
        WebviewOptions {
            profile: self.profile.as_deref().and_then(super::profiles::folder),
            ..WebviewOptions::url(url)
        }
    }

    fn is_main(&self) -> bool {
        self.profile.is_none()
    }

    /// Chromium loaded the installed extensions at launch; this finds out
    /// their ids and opens their host pages.
    fn load_installed(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            // Chromium can be slow to answer right after it starts, most of
            // all when no page is loading: after a crash the tabs come back
            // asleep, and a window behind others gets little time to run. One
            // unanswered question used to leave every extension, Orbit's own
            // included, off until the next launch. So it is asked again.
            let mut attempt = 1;
            let loaded = loop {
                let answer = cx
                    .background_executor()
                    .spawn(async { gpui_cef::extensions::loaded() })
                    .await;
                match answer {
                    Ok(loaded) => break loaded,
                    Err(error) if attempt < LIST_ATTEMPTS => {
                        log::warn!("could not list extensions, asking again: {error}");
                        attempt += 1;
                    }
                    Err(error) => {
                        log::error!("could not list extensions: {error}");
                        return;
                    }
                }
            };
            this.update(cx, |this, cx| {
                cx.set_global(Launched(loaded));
                this.load_for_profile(cx);
                this.dev_install(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Puts this profile's extensions up, and has what Chromium loaded but
    /// this profile does not have turned off.
    fn load_for_profile(&mut self, cx: &mut Context<Self>) {
        let loaded = cx
            .try_global::<Launched>()
            .map(|launched| launched.0.clone())
            .unwrap_or_default();
        let id_of = |dir: &Path| {
            loaded
                .iter()
                .find(|(_, path)| same_path(path, dir))
                .map(|(id, _)| id.clone())
        };
        // Orbit's own first: it turns the others off, and tells tab ids.
        let mut dirs = extensions::installed_dirs();
        dirs.sort_by_key(|dir| !extensions::is_core(dir));
        let all_members = dirs
            .first()
            .map(|dir| extensions::all_members(dir))
            .unwrap_or_default();
        for dir in dirs {
            let id = id_of(&dir);
            let mut info = match extensions::info(&dir) {
                Ok(info) => info,
                Err(error) => {
                    log::warn!("{}: {error}", dir.display());
                    continue;
                }
            };
            if extensions::is_core(&dir) {
                match id {
                    Some(id) => self.add(id, info, cx),
                    None => log::warn!("Chromium did not load Orbit's own extension"),
                }
                continue;
            }
            let state = extensions::state_from(&all_members, &dir, &self.key);
            match (state, id) {
                // Turned on as well: Chromium can keep a profile's "off" from
                // before, from a copy of its own installer's or a launch
                // that did not finish.
                (Some(true), Some(id)) => {
                    self.pending.push((id.clone(), true));
                    info.enabled = true;
                    self.add(id, info, cx)
                }
                (Some(true), None) if self.is_main() => {
                    log::warn!("Chromium did not load {}", dir.display())
                }
                // Added here while Orbit ran: it starts with the next launch.
                (Some(true), None) => {
                    self.needs_restart.push(info.name.clone());
                    info.enabled = true;
                    self.disabled.push(Disabled { id: None, info });
                }
                (Some(false), id) => {
                    if let Some(id) = &id {
                        self.pending.push((id.clone(), false));
                    }
                    info.enabled = false;
                    self.disabled.push(Disabled { id, info });
                }
                (None, Some(id)) => self.pending.push((id, false)),
                (None, None) => {}
            }
        }
        self.flush_pending(cx);
        let wanted = crate::dev::var("ORBIT_DEV_EXTENSION_PROFILE").ok();
        if !self.is_main() && wanted.as_deref() == self.profile.as_deref() {
            self.dev_install_here(cx);
            self.dev_press(cx);
        }
        cx.notify();
    }

    /// An extension's info, saying whether it is on in this profile.
    fn as_here(&self, mut info: Info) -> Info {
        info.enabled = extensions::state_in(&info.dir, &self.key) == Some(true);
        info
    }

    /// Makes the changes that waited for Orbit's own extension's page.
    fn flush_pending(&mut self, cx: &App) {
        if !self.core_ready {
            return;
        }
        for (id, enabled) in std::mem::take(&mut self.pending) {
            self.set_enabled_in_chromium(&id, enabled, cx);
        }
    }

    /// Dev tools, to try extensions without a mouse:
    /// - `ORBIT_DEV_EXTENSION=<folder>[,<folder>...]` installs those with no
    ///   prompt.
    /// - `ORBIT_DEV_STORE_EXTENSION=<id>` does the same from the Web Store.
    /// - `ORBIT_DEV_EXTENSION_PROFILE=<profile>` makes those two install into
    ///   that profile's spaces instead of the main one.
    /// - `ORBIT_DEV_EXTENSION_OFFER=<folder>[,<folder>...]` shows the prompt for
    ///   those.
    /// - `ORBIT_DEV_EXTENSION_PRESS=<name>` presses that extension's button after
    ///   a few seconds.
    /// - `ORBIT_DEV_EXTENSION_REMOVE=<name>` removes it after a few more.
    /// - ORBIT_DEV_EXTENSIONS_MENU=1 opens the puzzle button's list.
    /// - ORBIT_DEV_EXTENSIONS_CLUSTER=1 shows the bubbles of those not pinned,
    ///   as if the pointer stayed on the pinned ones; `replay` has them go
    ///   and come back over and over.
    /// - ORBIT_DEV_MANAGE_EXTENSIONS=1 opens the Manage Extensions page.
    fn dev_install(&mut self, cx: &mut Context<Self>) {
        if crate::dev::var("ORBIT_DEV_EXTENSION_PROFILE").is_err() {
            self.dev_install_here(cx);
        }
        self.dev_tools(cx);
    }

    /// The installing part of [`Self::dev_install`], in the hub it is for.
    fn dev_install_here(&mut self, cx: &mut Context<Self>) {
        if let Ok(folders) = crate::dev::var("ORBIT_DEV_EXTENSION") {
            let stage = |folder| extensions::stage(Path::new(folder), None);
            match folders.split(',').map(stage).collect() {
                Ok(staged) => self.install(staged, true, cx).detach(),
                Err(error) => log::error!("ORBIT_DEV_EXTENSION: {error}"),
            }
        }
        if let Ok(id) = crate::dev::var("ORBIT_DEV_STORE_EXTENSION") {
            cx.spawn(async move |this, cx| {
                let staged = cx
                    .background_executor()
                    .spawn(async move { extensions::stage_from_store(&id) })
                    .await;
                match staged {
                    Ok(staged) => this
                        .update(cx, |this, cx| this.install(vec![staged], true, cx).detach())
                        .ok(),
                    Err(error) => {
                        log::error!("ORBIT_DEV_STORE_EXTENSION: {error}");
                        None
                    }
                };
            })
            .detach();
        }
    }

    fn dev_tools(&mut self, cx: &mut Context<Self>) {
        if let Ok(folders) = crate::dev::var("ORBIT_DEV_EXTENSION_OFFER") {
            self.stage_folders(folders.split(',').map(PathBuf::from).collect(), cx);
        }
        if crate::dev::var("ORBIT_DEV_MANAGE_EXTENSIONS").is_ok() {
            if let Some(url) = extensions::page_url("extensions") {
                self.open_page(url, cx);
            }
        }
        if crate::dev::var("ORBIT_DEV_EXTENSION_PROFILE").is_err() {
            self.dev_press(cx);
        }
    }

    /// ORBIT_DEV_EXTENSION_PRESS and _REMOVE, in the hub they are for.
    fn dev_press(&mut self, cx: &mut Context<Self>) {
        let press = crate::dev::var("ORBIT_DEV_EXTENSION_PRESS").ok();
        let remove = crate::dev::var("ORBIT_DEV_EXTENSION_REMOVE").ok();
        if press.is_none() && remove.is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let find = |this: &Self, name: &str| {
                let found = this.extensions.iter().find(|e| e.info.name.contains(name));
                found.map(|extension| extension.id.clone())
            };
            cx.background_executor().timer(Duration::from_secs(6)).await;
            if let Some(name) = press {
                this.update(cx, |this, cx| {
                    if let Some(id) = find(this, &name) {
                        let anchor = this.default_anchor(cx);
                        this.press(&id, anchor, cx);
                    }
                })
                .ok();
            }
            cx.background_executor().timer(Duration::from_secs(8)).await;
            if let Some(name) = remove {
                this.update(cx, |this, cx| {
                    if let Some(id) = find(this, &name) {
                        let dir = this.extension(&id).map(|e| e.info.dir.clone());
                        let key = dir.as_deref().map(extensions::folder_key);
                        this.remove(&key.unwrap_or_default(), cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Drops handles, observers, and cached bounds for closed browser windows.
    fn prune_windows(&mut self, cx: &App) {
        let mut closed = Vec::new();
        self.windows.retain(|(id, handle)| {
            if handle.read(cx).is_ok() {
                true
            } else {
                closed.push(*id);
                false
            }
        });
        for id in closed {
            self.window_observers.remove(&id);
            self.window_bounds.remove(&id);
        }
    }

    fn add(&mut self, id: String, info: Info, cx: &mut Context<Self>) {
        self.prune_windows(cx);
        let Some((_, handle)) = self.windows.first().copied() else {
            return;
        };
        let bridge = format!("chrome-extension://{id}/orbit_bridge/");
        let url = format!("{bridge}host.html");
        // Off-screen and never shown, so it costs no drawing. It outlives the
        // window it is made in: only a native page needs its window.
        let page = self.page_options(url.clone());
        let host = handle.update(cx, |_, window, cx| {
            cx.new(|cx| {
                Webview::new(
                    window,
                    cx,
                    WebviewOptions {
                        frame_rate: 1,
                        suppress_osr_frames: true,
                        initial_bounds: Some(gpui::Bounds {
                            origin: gpui::point(px(0.), px(0.)),
                            size: gpui::size(px(1.), px(1.)),
                        }),
                        // Any extension can send a page it knows the id of
                        // elsewhere with Chromium's own `tabs.update`, and
                        // what loads there could then say anything. Orbit's
                        // own host page is bound the same way.
                        message_source: Some(extensions::host_message_source(&id)),
                        ..page
                    },
                )
            })
        });
        let Ok(host) = host else { return };
        // Sent elsewhere it can no longer speak, and neither can its extension.
        let keep_home = cx.observe(&host, move |_, host, cx| {
            let host = host.read(cx);
            // On that very page, whatever follows it: another file of the
            // bridge's folder could take messages in its name, though it is
            // not running the script that sends them.
            let page = host.url();
            let page = page.split(['#', '?']).next().unwrap_or_default();
            if !host.is_loading() && page != url {
                log::warn!("an extension's host page was sent elsewhere");
                log::debug!("it was sent to {}", host.url());
                host.load_url(&url);
            }
        });
        if extensions::is_core(&info.dir) {
            let messages = cx.subscribe(&host, |this, host, event: &WebviewEvent, cx| {
                match event {
                    WebviewEvent::Message(message) => this.on_core_message(message, cx),
                    // Orbit's pages speak through it, the welcome page too.
                    WebviewEvent::Crashed(_) => restart_host(&host, cx),
                    _ => {}
                }
            });
            // Orbit's own pages live in the main profile only.
            if self.is_main() {
                extensions::core_loaded(&id);
                cx.set_global(CoreHost(host.clone()));
            }
            self.core = Some((host, [messages, keep_home]));
            return;
        }
        let extension = id.clone();
        let ext_broken = id.clone();
        let messages = cx.subscribe(
            &host,
            move |this, host, event: &WebviewEvent, cx| match event {
                WebviewEvent::Message(message) => {
                    if let Some(ext) = this.extensions.iter_mut().find(|e| e.id == ext_broken) {
                        ext.host_broken = false;
                    }
                    this.on_call(&extension, message, cx);
                }
                WebviewEvent::Crashed(_) => {
                    if let Some(ext) = this.extensions.iter_mut().find(|e| e.id == ext_broken) {
                        ext.host_broken = true;
                    }
                    restart_host(&host, cx);
                }
                _ => {}
            },
        );
        self.extensions.retain(|extension| extension.id != id);
        self.extensions.push(Extension {
            id,
            info,
            host,
            host_broken: false,
            _subscriptions: [messages, keep_home],
        });
        self.extensions
            .sort_by_key(|extension| extension.info.name.to_lowercase());
        self.refresh_shortcuts(cx);
        self.schedule_sync(cx);
        self.send_manage_state(cx);
        cx.notify();
    }

    fn on_core_message(&mut self, message: &str, cx: &mut Context<Self>) {
        // This is what Orbit's pages' requests rest on. Those travel as console
        // lines, which any page can write, but only into its own webview. The
        // engine takes a line here only if `core.js` wrote it while a page
        // of orbit-core's own folder was showing (`message_source`, checked
        // as each line is written, not when it is handled), and Orbit's pages
        // reach `core.js` on a channel closed to every other origin. This
        // check is a second one: should the webview be showing anything else
        // by now, nothing it said counts.
        let at_home = self
            .core
            .as_ref()
            .is_some_and(|(core, _)| extensions::is_core_host(&core.read(cx).url()));
        if !at_home {
            log::warn!("ignored a message from somewhere other than Orbit's own page");
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(message) else {
            return;
        };
        if message["ready"] == true {
            self.core_ready = true;
            self.flush_pending(cx);
            self.schedule_sync(cx);
            if self.is_main() {
                cx.defer(move |cx| super::pages::on_core_message(&message, cx));
            } else {
                // Its history can be asked for now, and the command bar may
                // have wanted it already.
                let key = self.key.clone();
                cx.defer(move |cx| super::pages::refresh_history(&key, cx));
            }
            return;
        }
        if let Ok(targets) = serde_json::from_value::<Vec<(String, i64)>>(message.clone()) {
            // Each answer is the whole list, so closed pages drop out.
            self.tab_ids = targets.into_iter().collect();
            self.schedule_sync(cx);
        } else if message["on"] == true {
            // Back on: only now can its host page load.
            let id = message["enabled"].as_str().unwrap_or_default();
            let index = self
                .disabled
                .iter()
                .position(|d| d.id.as_deref() == Some(id));
            if let Some(disabled) = index.map(|index| self.disabled.remove(index)) {
                self.add(id.to_string(), disabled.info, cx);
            } else if let Some(extension) = self.extension(id) {
                // Its page opened while it was still off, and found nothing.
                let url = format!("chrome-extension://{id}/orbit_bridge/host.html");
                let host = extension.host.read(cx);
                let current = host.url();
                let current_page = current.split(['#', '?']).next().unwrap_or_default();
                if current_page != url || extension.host_broken {
                    host.load_url(&url);
                }
            }
        } else if message.get("history").is_some() {
            // Each profile has its own, and answers for its own.
            let key = self.key.clone();
            cx.defer(move |cx| super::pages::on_history(&key, &message["history"], cx));
        } else if !self.is_main() {
            // Orbit's pages, and what they ask, are the main profile's.
        } else if let Some(action) = message["manage"]["action"].as_str() {
            let key = message["manage"]["key"].as_str().unwrap_or_default();
            self.on_manage(action, key, cx);
        } else {
            // After this update: pages reach into windows, which reach back.
            cx.defer(move |cx| super::pages::on_core_message(&message, cx));
        }
    }

    // The Manage Extensions page

    fn on_manage(&mut self, action: &str, key: &str, cx: &mut Context<Self>) {
        // The page is the main profile's, but it is about the space in front.
        if self.is_main() {
            if let Some(profile) = self.space_profile(cx) {
                Hub::start_for(&profile, cx);
                if let Some(other) = hub_for(Some(&profile), cx) {
                    let (action, key) = (action.to_string(), key.to_string());
                    other.update(cx, |other, cx| other.on_manage(&action, &key, cx));
                    return;
                }
            }
        }
        match action {
            "list" => self.send_manage_state(cx),
            "enable" => self.enable(key, cx),
            "disable" => self.disable(key, cx),
            "pin" => self.set_pin(key, true, cx),
            "unpin" => self.set_pin(key, false, cx),
            "toggle_pin" => self.toggle_pin(key, cx),
            "remove" => self.remove(key, cx),
            "options" => {
                let id = self
                    .extensions
                    .iter()
                    .find(|extension| extensions::folder_key(&extension.info.dir) == key)
                    .map(|extension| extension.id.clone());
                if let Some(id) = id {
                    self.open_options(&id, cx);
                }
            }
            "store" => self.open_page(STORE_URL.to_string(), cx),
            "update" => self.check_updates(true, cx),
            "ublock" => self.install_ublock_lite(cx),
            "folder" => {
                let Some((_, handle)) = self.focused_window(cx) else {
                    return;
                };
                handle.update(cx, |this, _, cx| this.load_unpacked(cx)).ok();
            }
            _ => log::warn!("unknown request from Manage Extensions: {action}"),
        }
    }

    /// Tells the Manage Extensions page, if it is open, what there is.
    fn send_manage_state(&self, cx: &App) {
        let mut list: Vec<&Info> = self
            .extensions
            .iter()
            .map(|extension| &extension.info)
            .chain(self.disabled.iter().map(|disabled| &disabled.info))
            .collect();
        list.sort_by_key(|info| info.name.to_lowercase());
        let extensions: Vec<_> = list
            .into_iter()
            .map(|info| {
                let pinned = info.enabled && self.is_pinned(info);
                manage_entry(info, pinned)
            })
            .collect();
        let state = json!({
            "extensions": extensions,
            "checking": self.checking_updates,
            "note": self.update_note,
            "hasBlocker": self.has(extensions::UBLOCK_LITE),
            "space": self.space_name(cx),
            "maxPinned": MAX_PINNED,
            "pinnedCount": self.shown_pins().len(),
        });
        // Through the main profile's page, which is where Orbit's pages are.
        eval_in_core(&format!("window.__orbitManage?.({state})"), cx);
    }

    /// The profile of the space in front, if it has one of its own.
    fn space_profile(&self, cx: &App) -> Option<String> {
        let (_, handle) = self.focused_window(cx)?;
        handle.read(cx).ok()?.space().profile.clone()
    }

    /// What the Manage Extensions page calls this hub's extensions: the
    /// space in front, when it is on this profile.
    fn space_name(&self, cx: &App) -> Option<String> {
        let (_, handle) = self.focused_window(cx)?;
        let space = handle.read(cx).ok()?.space();
        let here = super::profiles::same(space.profile.as_deref(), self.profile.as_deref());
        here.then(|| space.name.clone())
    }

    /// Whether this profile has an extension of this id, on or off. A Web
    /// Store extension's folder is named by its id.
    fn has(&self, id: &str) -> bool {
        let is_it = |info: &Info| extensions::folder_key(&info.dir) == id;
        self.extension(id).is_some()
            || self.extensions.iter().any(|e| is_it(&e.info))
            || self
                .disabled
                .iter()
                .any(|d| d.id.as_deref() == Some(id) || is_it(&d.info))
    }

    /// Shows a page in a tab, the one already showing it if there is one.
    fn open_page(&mut self, url: String, cx: &mut Context<Self>) {
        let Some((_, handle)) = self.focused_window(cx) else {
            return;
        };
        handle
            .update(cx, |this, window, cx| this.show_page(url, window, cx))
            .ok();
    }

    /// Stops an extension without losing its data, which uninstalling it for
    /// a while would risk.
    fn disable(&mut self, key: &str, cx: &mut Context<Self>) {
        let index = self
            .extensions
            .iter()
            .position(|extension| extensions::folder_key(&extension.info.dir) == key);
        let Some(extension) = index.map(|index| self.extensions.remove(index)) else {
            return;
        };
        self.forget_pages_of(&extension.id, cx);
        self.set_enabled_in_chromium(&extension.id, false, cx);
        extensions::set_state_in(&extension.info.dir, &self.key, Some(false));
        let info = extensions::info(&extension.info.dir).unwrap_or(extension.info);
        let info = self.as_here(info);
        self.disabled.push(Disabled {
            id: Some(extension.id),
            info,
        });
        self.refresh_shortcuts(cx);
        self.send_manage_state(cx);
        cx.notify();
    }

    /// Closes what an extension has open and drops what it asked for, for when
    /// it stops running.
    fn forget_pages_of(&mut self, extension: &str, cx: &mut Context<Self>) {
        let open = self.popup.as_ref();
        if open.is_some_and(|popup| popup.extension == extension) {
            self.close_popup(cx);
        }
        self.close_windows_of(extension, cx);
        // Asked for by a run of it that is over: turned down, for any part of
        // it still waiting.
        let (held, kept) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|(owner, ..)| owner == extension);
        self.held = kept;
        for (_, call, _) in held {
            self.reply(extension, &call.id, Err(windows::NOT_YET.into()), cx);
        }
        update_menus(&self.key, |menus| menus.remove_all(extension));
        self.active_tabs.remove(extension);
        self.badges.remove_extension(extension);
        self.icons.remove(extension);
        self.tab_icons.retain(|(owner, _), _| owner != extension);
        self.popup_pages.remove_extension(extension);
        self.panel_paths.remove_extension(extension);
        self.panel_enabled.remove_extension(extension);
        self.panel_on_click.remove(extension);
        self.tokens.retain(|(owner, _), _| owner != extension);
        self.later.retain(|later| later.extension != extension);
    }

    fn enable(&mut self, key: &str, cx: &mut Context<Self>) {
        let index = self
            .disabled
            .iter()
            .position(|disabled| extensions::folder_key(&disabled.info.dir) == key);
        let Some(index) = index else { return };
        extensions::set_state_in(&self.disabled[index].info.dir, &self.key, Some(true));
        if let Ok(info) = extensions::info(&self.disabled[index].info.dir) {
            self.disabled[index].info = self.as_here(info);
        }
        if let Some(id) = self.disabled[index].id.clone() {
            // Moves over when Chromium says it is done (`on_core_message`).
            self.set_enabled_in_chromium(&id, true, cx);
            return;
        }
        // Off since launch: Chromium has yet to load it, which it does live
        // only in the main profile.
        if !self.is_main() {
            let name = self.disabled[index].info.name.clone();
            self.ask_restart(name, cx);
            self.send_manage_state(cx);
            return;
        }
        let disabled = self.disabled.remove(index);
        let dir = disabled.info.dir.clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { gpui_cef::extensions::load(&dir) })
                .await;
            this.update(cx, |this, cx| match loaded {
                Ok(id) => {
                    // An update leaves this behind for one Chromium has as
                    // turned off, and loading alone may not turn it on.
                    this.set_enabled_in_chromium(&id, true, cx);
                    this.add(id, disabled.info, cx);
                }
                Err(error) => {
                    log::error!("could not turn an extension on: {error}");
                    this.disabled.push(disabled);
                    this.offer = Some(Offer::Failed(error));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_enabled_in_chromium(&mut self, id: &str, enabled: bool, cx: &App) {
        if !self.core_ready {
            self.pending.push((id.to_string(), enabled));
            return;
        }
        if let Some((core, _)) = &self.core {
            let id = Value::from(id);
            core.read(cx)
                .eval(&format!("window.__orbitSetEnabled?.({id}, {enabled})"));
        }
    }

    fn extension(&self, id: &str) -> Option<&Extension> {
        self.extensions.iter().find(|extension| extension.id == id)
    }

    // The bridge

    /// A call from an extension, through its host page.
    fn on_call(&mut self, extension: &str, message: &str, cx: &mut Context<Self>) {
        let Some(call) = parse_call(message) else {
            log::warn!("{extension} sent something that is not a call");
            return;
        };
        self.run_and_answer(extension, &call, cx);
    }

    fn run_and_answer(&mut self, extension: &str, call: &Call, cx: &mut Context<Self>) {
        let call = call.clone();
        match self.run_call(extension, &call, cx) {
            Ok(Outcome::Done(value)) => self.reply(extension, &call.id, Ok(value), cx),
            Ok(Outcome::Opened(waiting)) => self.later.push(Later {
                extension: extension.to_string(),
                call: call.id,
                waiting,
                asked: Instant::now(),
            }),
            Ok(Outcome::Pending) => {}
            Err(error) => self.reply(extension, &call.id, Err(error), cx),
        }
        self.schedule_sync(cx);
    }

    /// Whether the window an extension's popup, panel or command would go to
    /// is a first run, which has room for none of them. Another window, an
    /// agent's say, is the browser as ever.
    fn first_run_in_front(&self, cx: &App) -> bool {
        self.focused_window(cx)
            .is_some_and(|(_, handle)| handle.read(cx).is_ok_and(|this| this.is_onboarding()))
    }

    /// Tells an extension its call is kept for later, so it waits longer.
    fn hold(&self, extension: &str, call: &str, cx: &App) {
        let script = format!("window.__orbitHold?.({})", Value::from(call));
        if let Some(extension) = self.extension(extension) {
            extension.host.read(cx).eval(&script);
        }
    }

    fn reply(&self, extension: &str, call: &str, result: Result<Value, String>, cx: &App) {
        let (value, error) = match result {
            Ok(value) => (value, Value::Null),
            Err(error) => (Value::Null, Value::String(error)),
        };
        let script = format!(
            "window.__orbitReply?.({}, {value}, {error})",
            Value::from(call)
        );
        if let Some(extension) = self.extension(extension) {
            extension.host.read(cx).eval(&script);
        }
    }

    /// What an extension declared. Nothing, for one no longer loaded.
    fn access_of(&self, extension: &str) -> Access {
        self.extension(extension)
            .map(|extension| extension.info.access.clone())
            .unwrap_or_default()
    }

    /// The tabs activeTab lets an extension see right now.
    fn granted_tabs(&self, extension: &str) -> HashSet<i64> {
        self.active_tabs
            .get(extension)
            .map(|tabs| tabs.keys().copied().collect())
            .unwrap_or_default()
    }

    /// A tab, the way this extension is allowed to have it.
    fn tab_seen_by(&self, extension: &str, tab: Value) -> Value {
        access::tab_for(
            &self.access_of(extension),
            &self.granted_tabs(extension),
            tab,
        )
    }

    /// The user just pressed an extension: for an extension asking for
    /// activeTab, that hands it the tab in front of them.
    fn grant_active_tab(&mut self, extension: &str, cx: &App) {
        if !self.access_of(extension).has("activeTab") {
            return;
        }
        let snapshot = self.snapshot(cx);
        let tab = self
            .active_tab_id(cx)
            .and_then(|id| snapshot.tabs.iter().find(|tab| tab["id"] == id));
        let grant = tab.and_then(|tab| {
            let origin = tab["url"].as_str().and_then(access::grantable_origin)?;
            Some((tab["id"].as_i64()?, origin))
        });
        if let Some((tab, origin)) = grant {
            self.active_tabs
                .entry(extension.to_string())
                .or_default()
                .insert(tab, origin);
        }
    }

    /// Drops what no longer applies to `now`'s tabs: grants for tabs that left
    /// their site, and badges and popups of tabs that closed.
    fn prune_for_tabs(&mut self, now: &Snapshot, cx: &mut Context<Self>) {
        let url_of = |id: i64| {
            now.tabs
                .iter()
                .find(|tab| tab["id"] == id)
                .and_then(|tab| tab["url"].as_str())
        };
        for tabs in self.active_tabs.values_mut() {
            tabs.retain(|tab, origin| {
                url_of(*tab).and_then(access::origin).as_deref() == Some(origin.as_str())
            });
        }
        let live = |tab: &Option<i64>| tab.is_none_or(|tab| url_of(tab).is_some());
        let closed_tab_panels: Vec<_> = self
            .panels
            .keys()
            .filter(|key| !live(&key.tab_id))
            .copied()
            .collect();
        for key in closed_tab_panels {
            self.close_panel(key, cx);
        }
        self.panel_paths.retain_live_tabs(live);
        self.panel_enabled.retain_live_tabs(live);
        self.badges.retain_live_tabs(live);
        self.tab_icons.retain(|(_, tab), _| {
            i64::try_from(*tab)
                .ok()
                .is_some_and(|id| url_of(id).is_some())
        });
        self.popup_pages.retain_live_tabs(live);
    }

    /// Answers the calls whose new page has its id by now.
    fn answer_later(&mut self, cx: &App) {
        for later in std::mem::take(&mut self.later) {
            let value = match &later.waiting {
                Waiting::Tab {
                    tab,
                    window,
                    window_id,
                    as_window,
                } => {
                    let tab = window.read(cx).ok().and_then(|browser| {
                        browser.extension_tab_info(*tab, *window_id, &self.tab_ids, cx)
                    });
                    tab.map(|tab| {
                        let id = tab["id"].as_i64().unwrap_or_default();
                        let tab = self.tab_seen_by(&later.extension, tab);
                        if *as_window {
                            json!({
                                "id": TAB_WINDOW_BASE + id,
                                "focused": true,
                                "incognito": false,
                                "type": "normal",
                                "state": "normal",
                                "alwaysOnTop": false,
                                "tabs": [tab],
                            })
                        } else {
                            tab
                        }
                    })
                }
                Waiting::PageWindow(id) => self.page_window_info(*id, &later.extension, cx),
            };
            match value {
                Some(value) => self.reply(&later.extension, &later.call, Ok(value), cx),
                None if later.asked.elapsed() > LATER_LIMIT => self.reply(
                    &later.extension,
                    &later.call,
                    Err("The page went away".into()),
                    cx,
                ),
                None => self.later.push(later),
            }
        }
    }

    fn run_call(
        &mut self,
        extension: &str,
        call: &Call,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        if self
            .held
            .iter()
            .any(|(owner, held, _)| owner == extension && held.id == call.id)
        {
            self.hold(extension, &call.id, cx);
            return Ok(Outcome::Pending);
        }
        if self
            .later
            .iter()
            .any(|later| later.extension == extension && later.call == call.id)
            || self.has_in_flight_auth(extension, &call.id)
        {
            return Ok(Outcome::Pending);
        }
        let args = call.args.as_slice();
        let first = args.first().unwrap_or(&Value::Null);
        let second = args.get(1).unwrap_or(&Value::Null);
        let done = |value| Ok(Outcome::Done(value));
        let access = self.access_of(extension);
        let needs = |permission: &str| {
            if access.has(permission) {
                Ok(())
            } else {
                Err(format!("This extension does not have {permission}"))
            }
        };
        if let Some((ns, _)) = call.method.split_once('.') {
            if matches!(ns, "sidePanel" | "contextMenus" | "identity") {
                needs(ns)?;
            }
        }
        match call.method.as_str() {
            "state" => {
                if let Some(active) = self.active_tab_id(cx) {
                    self.unfreeze_tab(active, cx);
                }
                let snapshot = self.snapshot(cx);
                let granted = self.granted_tabs(extension);
                let tabs: Vec<_> = snapshot
                    .tabs
                    .into_iter()
                    .map(|tab| access::tab_for(&access, &granted, tab))
                    .collect();
                done(json!({
                    "tabs": tabs,
                    "windows": snapshot.windows,
                    "focused": snapshot.focused,
                }))
            }
            "tabs.create" => self.create_tab(extension, first, cx),
            "tabs.remove" => {
                let ids: Vec<i64> = first
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_i64)
                    .collect();
                // All or none, as Chrome checks them all first.
                if ids.iter().any(|id| self.holds_welcome(*id, cx)) {
                    return Err(windows::NOT_YET.into());
                }
                for id in ids {
                    self.close_tab(id, cx);
                }
                done(Value::Null)
            }
            // Asked by the shim before what it does with Chromium itself:
            // reloading a tab, going back or forward in it, unloading it.
            "tabs.mayChange" => {
                let id = first.as_i64().ok_or("no tab id")?;
                self.unfreeze_tab(id, cx);
                match self.holds_welcome(id, cx) {
                    true => Err(windows::NOT_YET.into()),
                    false => done(Value::Null),
                }
            }
            "tabs.update" => {
                let id = first.as_i64().ok_or("no tab id")?;
                self.unfreeze_tab(id, cx);
                self.update_tab(extension, id, second, cx)
                    .map(Outcome::Done)
            }
            "tabs.captureVisibleTab" => self.capture_tab(extension, &call.id, first, second, cx),
            // A popup asked for during a first run waits for it to be done,
            // to open in a window of its own as it would have.
            "windows.create"
                if crate::browser::onboarding_under_way() && windows::is_popup(first) =>
            {
                // One each: the newest stands for the rest, which are told no,
                // or an extension asking on every tab that loads behind the
                // welcome page would open a window for each when it is done.
                let older = self.held.iter().position(|(owner, ..)| owner == extension);
                if let Some(index) = older {
                    let (_, older, _) = self.held.remove(index);
                    self.reply(extension, &older.id, Err(windows::NOT_YET.into()), cx);
                }
                self.held
                    .push((extension.to_string(), call.clone(), Instant::now()));
                self.hold(extension, &call.id, cx);
                Ok(Outcome::Pending)
            }
            "windows.create" => self.create_window(extension, first, cx),
            "windows.update" => {
                let id = first.as_i64().ok_or("no window id")?;
                self.update_window(id, second, cx);
                self.refresh_bounds(cx);
                let snapshot = self.snapshot(cx);
                done(
                    snapshot
                        .windows
                        .into_iter()
                        .find(|window| window["id"] == id)
                        .unwrap_or_else(|| json!({ "id": id })),
                )
            }
            "windows.remove" => {
                let id = first.as_i64().ok_or("no window id")?;
                let onboarding = |handle: &WindowHandle<BrowserWindow>| {
                    handle.read(cx).is_ok_and(|this| this.is_onboarding())
                };
                if id >= TAB_WINDOW_BASE {
                    if !self.close_tab(id - TAB_WINDOW_BASE, cx) {
                        return Err(windows::NOT_YET.into());
                    }
                } else if self
                    .windows
                    .iter()
                    .any(|(window, handle)| *window == id && onboarding(handle))
                {
                    // A first run's window is the whole browser.
                    return Err(windows::NOT_YET.into());
                } else if self.is_sign_in_window(id) {
                    return Err(format!("No window with id: {id}"));
                } else if !self.close_page_window(id, cx) {
                    let window = self.windows.iter().find(|(window, _)| *window == id);
                    if let Some((_, handle)) = window {
                        handle
                            .update(cx, |_, window, _| window.remove_window())
                            .ok();
                    }
                }
                done(Value::Null)
            }
            "action.set" => {
                let name = first.as_str().ok_or("no action")?;
                self.set_action(extension, name, second, cx)?;
                done(Value::Null)
            }
            "action.openPopup" => {
                // Over a first run's welcome page there is no address bar
                // for it to hang from, nor anything of the browser to use.
                if self.first_run_in_front(cx) {
                    return Err(windows::NOT_YET.into());
                }
                let (page, anchor) = (self.popup_page(extension, cx), self.default_anchor(cx));
                let page = page.ok_or("This extension has no popup")?;
                self.open_popup(extension, &page, anchor, cx);
                done(Value::Null)
            }
            "sidePanel.open" => {
                // No room beside a first run's welcome page.
                if self.first_run_in_front(cx) {
                    return Err(windows::NOT_YET.into());
                }
                if let Some(tab_id) = first["tabId"].as_i64().or_else(|| self.active_tab_id(cx)) {
                    self.unfreeze_tab(tab_id, cx);
                }
                self.open_panel(extension, first, cx)?;
                done(Value::Null)
            }
            "sidePanel.close" => {
                self.close_panel_matching(extension, first, cx);
                done(Value::Null)
            }
            "sidePanel.setOptions" => {
                if let Some(tab_id) = first["tabId"].as_i64() {
                    self.unfreeze_tab(tab_id, cx);
                }
                self.set_panel_options(extension, first, cx)?;
                done(Value::Null)
            }
            "sidePanel.setPanelBehavior" => {
                if first["openPanelOnActionClick"] == true {
                    self.panel_on_click.insert(extension.to_string());
                } else {
                    self.panel_on_click.remove(extension);
                }
                done(Value::Null)
            }
            "runtime.contexts" => done(self.page_contexts(extension, cx).into()),
            "page.close" => {
                self.close_page(extension, first.as_i64(), second.as_str(), cx);
                done(Value::Null)
            }
            "contextMenus.create" => {
                let name = self
                    .extension(extension)
                    .map(|extension| extension.info.name.clone())
                    .unwrap_or_default();
                update_menus(&self.key, |menus| menus.create(extension, &name, first))?;
                done(Value::Null)
            }
            "contextMenus.update" => {
                update_menus(&self.key, |menus| menus.update(extension, first, second))?;
                done(Value::Null)
            }
            "contextMenus.remove" => {
                update_menus(&self.key, |menus| menus.remove(extension, first));
                done(Value::Null)
            }
            "contextMenus.removeAll" => {
                update_menus(&self.key, |menus| menus.remove_all(extension));
                done(Value::Null)
            }
            "identity.launchWebAuthFlow" => self.start_web_auth(extension, &call.id, first, cx),
            "identity.getAuthToken" => self.start_auth_token(extension, &call.id, first, cx),
            "identity.removeCachedAuthToken" => {
                let token = first["token"].as_str().unwrap_or_default();
                self.tokens
                    .retain(|(owner, _), (held, _)| owner != extension || held != token);
                done(Value::Null)
            }
            "identity.clearAllCachedAuthTokens" => {
                self.tokens.retain(|(owner, _), _| owner != extension);
                done(Value::Null)
            }
            _ => Err(format!(
                "{} does not support {}",
                crate::brand::SHORT_NAME,
                call.method
            )),
        }
    }

    fn focused_window(&self, cx: &App) -> Option<(i64, WindowHandle<BrowserWindow>)> {
        let active = cx.active_window();
        let live = |(_, handle): &&(i64, WindowHandle<BrowserWindow>)| handle.read(cx).is_ok();
        self.windows
            .iter()
            .filter(live)
            .find(|(_, handle)| Some(handle.window_id()) == active.map(|w| w.window_id()))
            .or_else(|| {
                self.windows
                    .iter()
                    .filter(live)
                    .find(|(id, _)| *id == self.seen.focused)
            })
            .or_else(|| self.windows.iter().find(live))
            .copied()
    }

    fn create_tab(
        &mut self,
        extension: &str,
        properties: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        let url = match properties["url"].as_str() {
            Some(url) => access::resolve_url(extension, url)?,
            None => super::home_url(),
        };
        let background = properties["active"].as_bool() == Some(false);
        let (window_id, handle) = self.focused_window(cx).ok_or("No window")?;
        let profile = self.profile.clone();
        let tab = handle
            .update(cx, |this, window, cx| {
                this.open_extension_tab(url, profile, background, window, cx)
            })
            .map_err(|error| error.to_string())?;
        Ok(Outcome::Opened(Waiting::Tab {
            tab,
            window: handle,
            window_id,
            as_window: false,
        }))
    }

    /// `windows.create` for an ordinary window: Orbit puts the page in a tab.
    fn create_window_as_tab(
        &mut self,
        extension: &str,
        url: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        match self.create_tab(extension, &json!({ "url": url }), cx)? {
            Outcome::Opened(Waiting::Tab {
                tab,
                window,
                window_id,
                ..
            }) => Ok(Outcome::Opened(Waiting::Tab {
                tab,
                window,
                window_id,
                as_window: true,
            })),
            other => Ok(other),
        }
    }

    /// The window and browser-side id of the tab extensions call `id`.
    fn find_tab(&self, id: i64, cx: &App) -> Option<(WindowHandle<BrowserWindow>, u64)> {
        self.windows.iter().find_map(|(_, handle)| {
            let tab = handle
                .read(cx)
                .ok()?
                .tab_with_extension_id(id, &self.tab_ids, cx)?;
            Some((*handle, tab))
        })
    }

    /// Resumes a frozen Chromium tab before an extension acts on it.
    fn unfreeze_tab(&self, id: i64, cx: &App) {
        let Some((handle, tab)) = self.find_tab(id, cx) else {
            return;
        };
        let Ok(browser) = handle.read(cx) else {
            return;
        };
        if let Some(webview) = browser
            .all_tabs()
            .find(|t| t.id == tab)
            .and_then(|t| t.webview.as_ref())
        {
            webview.read(cx).unfreeze();
        }
    }

    /// Whether an open extension side panel or active extension access holds
    /// a tab in `window_id` (optionally identified by Chromium `target_id`)
    /// so idle freezing/sleeping skips it.
    pub(in crate::browser) fn holds_target(
        &self,
        window_id: WindowId,
        target_id: Option<&str>,
    ) -> bool {
        let Some((ext_window_id, _)) = self
            .windows
            .iter()
            .find(|(_, handle)| handle.window_id() == window_id)
        else {
            return false;
        };
        let ext_tab_id = target_id.and_then(|id| self.tab_ids.get(id).copied());
        self.panel_or_access_holds(*ext_window_id, ext_tab_id)
    }

    fn panel_or_access_holds(&self, ext_window_id: i64, ext_tab_id: Option<i64>) -> bool {
        let panel_holds = self.panels.keys().any(|key| {
            key.window_id == ext_window_id
                && (key.tab_id.is_none() || (ext_tab_id.is_some() && key.tab_id == ext_tab_id))
        });
        let access_holds = ext_tab_id.is_some_and(|tid| {
            self.active_tabs
                .values()
                .any(|tabs| tabs.contains_key(&tid))
        });
        panel_holds || access_holds
    }

    /// Closes the tab extensions call `id`. Says no, closing nothing, for a
    /// first run's welcome page: it is all its window has.
    fn close_tab(&mut self, id: i64, cx: &mut Context<Self>) -> bool {
        if let Some(window) = self.page_window_with_tab(id, cx) {
            self.close_page_window(window, cx);
        } else if let Some((handle, tab)) = self.find_tab(id, cx) {
            if self.holds_welcome(id, cx) {
                return false;
            }
            handle
                .update(cx, |this, window, cx| this.close_tab(tab, window, cx))
                .ok();
        }
        true
    }

    /// Whether the tab extensions call `id` is a first run's welcome page,
    /// which none of them may change.
    fn holds_welcome(&self, id: i64, cx: &App) -> bool {
        self.find_tab(id, cx)
            .is_some_and(|(handle, tab)| handle.read(cx).is_ok_and(|this| this.holds_welcome(tab)))
    }

    fn update_tab(
        &mut self,
        extension: &str,
        id: i64,
        properties: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let url = properties["url"]
            .as_str()
            .map(|url| access::resolve_url(extension, url))
            .transpose()?;
        if let Some(window) = self.page_window_with_tab(id, cx) {
            return self.update_page_window_tab(window, url, extension, cx);
        }
        let (handle, tab) = self
            .find_tab(id, cx)
            .ok_or_else(|| format!("No tab with id: {id}."))?;
        // A first run's welcome page stays as it is, and says so.
        let changes = url.is_some() || properties["pinned"].is_boolean();
        if changes && self.holds_welcome(id, cx) {
            return Err(windows::NOT_YET.into());
        }
        let active = properties["active"].as_bool() == Some(true);
        let pinned = properties["pinned"].as_bool();
        let muted = properties["muted"].as_bool();
        handle
            .update(cx, |this, window, cx| {
                this.update_extension_tab(tab, url, active, pinned, muted, window, cx)
            })
            .map_err(|error| error.to_string())?;
        let window_id = self
            .windows
            .iter()
            .find(|(_, window)| *window == handle)
            .map_or(0, |(id, _)| *id);
        Ok(handle
            .read(cx)
            .ok()
            .and_then(|this| this.extension_tab_info(tab, window_id, &self.tab_ids, cx))
            .map_or(Value::Null, |tab| self.tab_seen_by(extension, tab)))
    }

    /// The picture behind `tabs.captureVisibleTab`. Chrome wants `<all_urls>`
    /// or activeTab for it, and never lets it near pages of the browser's own.
    fn capture_tab(
        &mut self,
        extension: &str,
        call: &str,
        window: &Value,
        options: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        let snapshot = self.snapshot(cx);
        // Below zero is `WINDOW_ID_CURRENT`.
        let window_id = window
            .as_i64()
            .filter(|id| *id >= 0)
            .unwrap_or(snapshot.focused);
        let tab = snapshot
            .tabs
            .iter()
            .find(|tab| tab["active"] == true && tab["windowId"] == window_id)
            .ok_or("No active tab")?;
        let id = tab["id"].as_i64().ok_or("No active tab")?;
        self.unfreeze_tab(id, cx);
        let url = tab["url"].as_str().unwrap_or_default();
        let allowed = self.granted_tabs(extension).contains(&id)
            || (self.access_of(extension).captures_everywhere()
                && access::host_matches("<all_urls>", url));
        if !allowed {
            return Err("Either the '<all_urls>' or 'activeTab' permission is required.".into());
        }
        let target = self
            .tab_ids
            .iter()
            .find(|(_, tab)| **tab == id)
            .map(|(target, _)| target.clone())
            .ok_or("No active tab")?;
        let format = match options["format"].as_str() {
            Some("png") => "png",
            None | Some("jpeg") => "jpeg",
            Some(format) => return Err(format!("Unknown image format: {format}")),
        };
        let quality =
            (format == "jpeg").then(|| options["quality"].as_u64().unwrap_or(92).min(100) as u8);
        let (extension, call) = (extension.to_string(), call.to_string());
        cx.spawn(async move |this, cx| {
            let picture = cx
                .background_executor()
                .spawn(async move { gpui_cef::extensions::capture_page(&target, format, quality) })
                .await;
            let result = picture.map(|data| format!("data:image/{format};base64,{data}").into());
            this.update(cx, |this, cx| this.reply(&extension, &call, result, cx))
                .ok();
        })
        .detach();
        Ok(Outcome::Pending)
    }

    /// The tab an action's badge or popup is being looked up for.
    fn active_tab_id(&self, cx: &App) -> Option<i64> {
        let (window_id, _) = self.focused_window(cx)?;
        self.snapshot(cx)
            .tabs
            .iter()
            .find(|tab| tab["active"] == true && tab["windowId"] == window_id)
            .and_then(|tab| tab["id"].as_i64())
    }

    fn set_action(
        &mut self,
        extension: &str,
        name: &str,
        details: &Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let tab = details["tabId"].as_i64();
        if let Some(tab) = tab {
            let known = self
                .snapshot(cx)
                .tabs
                .iter()
                .any(|known| known["id"] == tab);
            if !known {
                return Err(format!("No tab with id: {tab}."));
            }
        }
        match name {
            "setBadgeText" => {
                let text = details["text"].as_str().unwrap_or_default();
                self.badges.entry(extension, tab).or_default().text =
                    text.chars().take(MAX_BADGE).collect();
            }
            "setBadgeBackgroundColor" => {
                if let Some(color) = badge_color(&details["color"]) {
                    self.badges.entry(extension, tab).or_default().color = color;
                }
            }
            "setPopup" => {
                // An empty one means none, and clicks go to the extension.
                let page = match details["popup"].as_str().unwrap_or_default() {
                    "" => String::new(),
                    page => access::own_page(extension, page)
                        .ok_or_else(|| format!("Cannot use {page} as a popup"))?,
                };
                self.popup_pages.insert(extension, tab, page);
            }
            "setIcon" => {
                let image =
                    if let Some(data_url) = details["dataUrl"].as_str().filter(|s| !s.is_empty()) {
                        Some(
                            decode_icon_data_url(data_url)
                                .ok_or_else(|| "Invalid icon data URL".to_string())?,
                        )
                    } else if let Some(path) = details["path"].as_str().filter(|s| !s.is_empty()) {
                        let ext_dir = self
                            .extensions
                            .iter()
                            .find(|ext| ext.id == extension)
                            .map(|ext| ext.info.dir.as_path())
                            .ok_or_else(|| "Unknown extension".to_string())?;
                        Some(
                            decode_extension_icon_path(ext_dir, path)
                                .ok_or_else(|| format!("Invalid icon path: {path}"))?,
                        )
                    } else {
                        None
                    };
                if let Some(image) = image {
                    if let Some(tab_id) = tab.and_then(|id| u64::try_from(id).ok()) {
                        self.tab_icons
                            .insert((extension.to_string(), tab_id), image);
                    } else {
                        self.icons.insert(extension.to_string(), image);
                    }
                }
            }
            _ => {}
        }
        cx.notify();
        Ok(())
    }

    fn snapshot(&self, cx: &App) -> Snapshot {
        let focused_page = self.focused_page_window(cx);
        let mut snapshot = Snapshot {
            focused: focused_page
                .or(self.focused_window(cx).map(|(id, _)| id))
                .unwrap_or(-1),
            ..Default::default()
        };
        for (id, handle) in &self.windows {
            let Ok(browser) = handle.read(cx) else {
                continue;
            };
            snapshot
                .tabs
                .extend(browser.extension_tabs(*id, &self.tab_ids, cx));
            let window = self.window_info(*id, "normal", *id == snapshot.focused);
            snapshot.windows.push(window);
        }
        self.add_page_windows(&mut snapshot, cx);
        snapshot
    }

    /// A window, as `chrome.windows` gives them out.
    fn window_info(&self, id: i64, kind: &str, focused: bool) -> Value {
        let mut window = json!({
            "id": id,
            "focused": focused,
            "incognito": false,
            "type": kind,
            "state": "normal",
            "alwaysOnTop": false,
        });
        if let Some(bounds) = self.window_bounds.get(&id) {
            window["left"] = f32::from(bounds.origin.x).round().into();
            window["top"] = f32::from(bounds.origin.y).round().into();
            window["width"] = f32::from(bounds.size.width).round().into();
            window["height"] = f32::from(bounds.size.height).round().into();
        }
        window
    }

    fn refresh_bounds(&mut self, cx: &mut App) {
        for (id, handle) in self.windows.clone() {
            if let Ok(bounds) = handle.update(cx, |_, window, _| window.bounds()) {
                self.window_bounds.insert(id, bounds);
            }
        }
        for window in &self.page_windows {
            if let Ok(bounds) = window.handle.update(cx, |_, window, _| window.bounds()) {
                self.window_bounds.insert(window.id, bounds);
            }
        }
    }

    fn schedule_sync(&mut self, cx: &mut Context<Self>) {
        if self.extensions.is_empty() || self.sync.is_some() {
            return;
        }
        self.sync = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SYNC_DELAY).await;
            this.update(cx, |this, cx| {
                this.sync = None;
                this.send_events(cx);
            })
            .ok();
        }));
    }

    /// Whether a loaded page's tab id has yet to be heard. If so, asks for
    /// them all again.
    fn request_tab_ids(&self, cx: &App) -> bool {
        let unknown = self.windows.iter().any(|(_, handle)| {
            handle.read(cx).is_ok_and(|browser| {
                browser.has_page_without_tab_id(self.profile.as_deref(), &self.tab_ids, cx)
            })
        }) || self.has_page_window_without_tab_id(cx);
        if unknown {
            if let Some((core, _)) = &self.core {
                core.read(cx).eval("window.__orbitTargets?.()");
            }
        }
        unknown
    }

    /// Tells extensions what changed since last time.
    fn send_events(&mut self, cx: &mut Context<Self>) {
        self.prune_windows(cx);
        let open: HashSet<i64> = self.windows.iter().map(|(id, _)| *id).collect();
        let closed_window_panels: Vec<_> = self
            .panels
            .keys()
            .filter(|key| !open.contains(&key.window_id))
            .copied()
            .collect();
        for key in closed_window_panels {
            self.close_panel(key, cx);
        }
        self.refresh_bounds(cx);
        if self.request_tab_ids(cx) {
            // Until it comes, or the core's page is up to answer.
            self.sync = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TAB_ID_RETRY).await;
                this.update(cx, |this, cx| {
                    this.sync = None;
                    this.send_events(cx);
                })
                .ok();
            }));
        }
        self.answer_later(cx);
        let now = self.snapshot(cx);
        if now == self.seen {
            return;
        }
        let events = changes(&self.seen, &now);
        self.prune_for_tabs(&now, cx);
        self.seen = now;
        for (name, args) in events {
            for extension in &self.extensions {
                let granted = self.granted_tabs(&extension.id);
                let Some(args) = access::event_for(name, &extension.info.access, &granted, &args)
                else {
                    continue;
                };
                let script = format!("window.__orbitEvent?.({}, {args})", Value::from(name));
                extension.host.read(cx).eval(&script);
            }
        }
    }

    /// Tells one extension of something only it should hear.
    fn send_event(&self, extension: &str, name: &str, args: Value, cx: &App) {
        let script = format!("window.__orbitEvent?.({}, {args})", Value::from(name));
        if let Some(extension) = self.extension(extension) {
            extension.host.read(cx).eval(&script);
        }
    }

    // The toolbar buttons

    fn popup_page(&self, extension: &str, cx: &App) -> Option<String> {
        let tab = self.active_tab_id(cx);
        let page = match self.popup_pages.get(extension, tab) {
            Some(page) => Some(page.clone()),
            None => self.extension(extension)?.info.popup.clone(),
        };
        page.filter(|page| !page.is_empty())
    }

    pub(super) fn badge(&self, extension: &str, tab: Option<i64>) -> Option<&Badge> {
        let non_empty = |t| self.badges.get(extension, t).filter(|b| !b.text.is_empty());
        tab.and_then(|t| non_empty(Some(t)))
            .or_else(|| non_empty(None))
    }

    pub(super) fn dynamic_icon(
        &self,
        extension: &str,
        tab: Option<i64>,
    ) -> Option<Arc<RenderImage>> {
        if let Some(tab_id) = tab.and_then(|id| u64::try_from(id).ok()) {
            if let Some(image) = self.tab_icons.get(&(extension.to_string(), tab_id)) {
                return Some(image.clone());
            }
        }
        self.icons.get(extension).cloned()
    }

    /// A click on an extension's button: its popup, or else its own handler.
    pub(super) fn press(&mut self, extension: &str, anchor: PopupAnchor, cx: &mut Context<Self>) {
        let just_closed = self
            .popup_closed
            .as_ref()
            .is_some_and(|(closed, at)| closed == extension && at.elapsed() < POPUP_REOPEN_GUARD);
        if just_closed {
            return;
        }
        self.grant_active_tab(extension, cx);
        let active_tab = self.active_tab_id(cx);
        if self.panel_on_click.contains(extension)
            && self.toggle_panel_for_tab(extension, active_tab, cx)
        {
            return;
        }
        if let Some(page) = self.popup_page(extension, cx) {
            self.open_popup(extension, &page, anchor, cx);
            return;
        }
        // Orbit has no menu of side panels, so with no popup this is the one way
        // to reach a panel. The extension still hears the click: it may open
        // the panel itself, which changes nothing.
        if self.panel_path(extension, active_tab).is_some() {
            self.toggle_panel_for_tab(extension, active_tab, cx);
        }
        if let Some(args) = action_clicked_args(self.active_tab_for(extension, cx)) {
            self.send_event(extension, "action.onClicked", args, cx);
        } else {
            self.request_tab_ids(cx);
        }
    }

    /// The active tab, the way this extension is allowed to have it.
    fn active_tab_for(&self, extension: &str, cx: &App) -> Option<Value> {
        let tab = self.active_tab_id(cx).and_then(|id| {
            self.snapshot(cx)
                .tabs
                .into_iter()
                .find(|tab| tab["id"] == id)
        });
        tab.map(|tab| self.tab_seen_by(extension, tab))
    }

    /// Top-right toolbar anchor, for popups an extension asks for itself.
    pub(super) fn default_anchor(&self, cx: &mut App) -> PopupAnchor {
        self.focused_window(cx)
            .and_then(|(_, handle)| {
                handle
                    .update(cx, |_, window, cx| {
                        let bounds = window.bounds();
                        PopupAnchor::for_window(
                            window,
                            cx,
                            bounds.origin.x + bounds.size.width - px(SIDEBAR_PAD_X),
                            bounds.origin.y
                                + px(crate::browser::top_tabs::toolbar_anchor_base_y() + 4.),
                            true,
                        )
                    })
                    .ok()
            })
            .unwrap_or_else(|| PopupAnchor {
                anchor_x: px(420.),
                anchor_y: px(80.),
                align_right: true,
                display_id: None,
                work_area: Bounds {
                    origin: point(px(0.), px(0.)),
                    size: size(px(1280.), px(800.)),
                },
            })
    }

    fn open_popup(
        &mut self,
        extension: &str,
        page: &str,
        anchor: PopupAnchor,
        cx: &mut Context<Self>,
    ) {
        self.close_popup(cx);
        let Some(page) = access::own_page(extension, page) else {
            log::warn!("{extension} asked for a popup outside itself");
            log::debug!("the popup it asked for was {page}");
            return;
        };
        let url = format!("chrome-extension://{extension}/{page}");
        let hub = cx.entity();
        let initial_bounds = compute_popup_bounds(anchor, size(px(320.), px(120.)));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(initial_bounds)),
            display_id: anchor.display_id,
            titlebar: None,
            // Background launches and test runs must not steal the keyboard.
            focus: !crate::launch_in_background(),
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let owner = extension.to_string();
        let page_options = self.page_options(url);
        let mut made = None;
        let opened = cx.open_window(options, |window, cx| {
            let page = cx.new(|cx| {
                Webview::new(
                    window,
                    cx,
                    WebviewOptions {
                        windowed: true,
                        corner_radius: POPUP_RADIUS,
                        ..page_options
                    },
                )
            });
            window.focus(&page.focus_handle(cx), cx);
            made = Some(page.clone());
            cx.new(|cx| PopupWindow::new(owner, page, hub, anchor, window, cx))
        });
        let owner_window_id = self.focused_window(cx).map(|(id, _)| id);
        match (opened, made) {
            (Ok(window), Some(page)) => {
                self.popup = Some(OpenPopup {
                    extension: extension.to_string(),
                    window,
                    page,
                    owner_window_id,
                })
            }
            (Err(error), _) => log::error!("could not open an extension's popup: {error}"),
            (Ok(_), None) => {}
        }
    }

    fn close_popup_if(&mut self, window_id: WindowId, cx: &mut Context<Self>) {
        if popup_matches_window(self.popup.as_ref().map(|p| p.window.window_id()), window_id) {
            self.close_popup(cx);
        }
    }

    fn on_popup_released(&mut self, window_id: WindowId) {
        if popup_matches_window(self.popup.as_ref().map(|p| p.window.window_id()), window_id) {
            if let Some(popup) = self.popup.take() {
                self.popup_closed = Some((popup.extension, Instant::now()));
            }
        }
    }

    fn close_popup(&mut self, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        self.popup_closed = Some((popup.extension, Instant::now()));
        // Not from inside a callback of that very window.
        cx.defer(move |cx| {
            popup
                .window
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        });
    }

    fn open_options(&mut self, extension: &str, cx: &mut Context<Self>) {
        let page = self
            .extension(extension)
            .and_then(|extension| extension.info.options.clone());
        if let Some(page) = page {
            if let Err(error) = self.create_tab(extension, &json!({ "url": page }), cx) {
                log::warn!("could not open an extension's options: {error}");
            }
        }
    }

    // Installing

    /// Fetches an extension from the store, to offer it: in the strip, or,
    /// `from_page`, in the prompt over the store page that asked.
    fn fetch_from_store(&mut self, id: String, from_page: bool, cx: &mut Context<Self>) {
        self.store_request = from_page.then(|| id.clone());
        self.offer = Some(Offer::Fetching);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { extensions::stage_from_store(&id) })
                .await;
            this.update(cx, |this, cx| {
                this.offer = Some(match result {
                    Ok(staged) => Offer::Ready {
                        items: vec![staged],
                        skipped: Vec::new(),
                    },
                    Err(error) => {
                        // The page's button only says to try again.
                        if from_page {
                            this.toast(
                                crate::i18n::tf(
                                    || format!("无法添加：{error}"),
                                    || format!("Could not add that: {error}"),
                                ),
                                cx,
                            );
                        }
                        Offer::Failed(error)
                    }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Orbit's answer to ads, through the same offer as any other extension.
    pub(super) fn install_ublock_lite(&mut self, cx: &mut Context<Self>) {
        if self.has(extensions::UBLOCK_LITE) {
            self.toast(
                crate::i18n::t(
                    "已安装 uBlock Origin Lite",
                    "uBlock Origin Lite is already here",
                )
                .into(),
                cx,
            );
        } else {
            self.fetch_from_store(extensions::UBLOCK_LITE.to_string(), false, cx);
        }
    }

    /// Fetches extensions from the Web Store by id and adds them, with no
    /// offer to accept: the user already picked them, when moving in from
    /// another browser. Those here already are left out. Says how many were
    /// added, once they are, and a sentence for each that could not be.
    fn import_from_store(
        &mut self,
        ids: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Task<(usize, Vec<String>)> {
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| !self.has(id) && !extensions::is_installed(id))
            .collect();
        cx.spawn(async move |this, cx| {
            let (items, mut failed) = cx
                .background_executor()
                .spawn(async move {
                    let (mut items, mut failed) = (Vec::new(), Vec::new());
                    for id in ids {
                        match extensions::stage_from_store(&id) {
                            Ok(staged) => items.push(staged),
                            Err(error) => failed.push(crate::i18n::tf(
                                || format!("无法从 Chrome 应用商店获取扩展程序 {id}：{error}。"),
                                || format!(
                                    "The extension {id} couldn't be fetched from the Chrome Web Store: {error}."
                                ),
                            )),
                        }
                    }
                    (items, failed)
                })
                .await;
            // Counted once they are in: one that fails to load is no more
            // there than one that never came.
            let mut count = 0;
            if !items.is_empty() {
                if let Ok(installing) = this.update(cx, |this, cx| this.install(items, false, cx)) {
                    let (added, mut not_added) = installing.await;
                    count = added;
                    failed.append(&mut not_added);
                }
            }
            (count, failed)
        })
    }

    fn stage_folders(&mut self, folders: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.store_request = None;
        self.offer = Some(Offer::Fetching);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (items, skipped) = cx
                .background_executor()
                .spawn(async move {
                    let (mut items, mut skipped) = (Vec::new(), Vec::new());
                    let all = folders.clone();
                    for folder in folders {
                        match extensions::stage(&folder, None) {
                            Ok(staged) => items.push(staged),
                            Err(error) => {
                                let name = extensions::info(&folder).map_or_else(
                                    |_| crate::i18n::t("一个扩展程序", "One extension").to_string(),
                                    |info| info.name,
                                );
                                let Some(replacement) = extensions::replacement_for(&folder) else {
                                    skipped.push(format!("{name}: {error}"));
                                    continue;
                                };
                                skipped.push(crate::i18n::tf(
                                    || format!("{name}：{error}。可由 {} 替代", replacement.name),
                                    || {
                                        format!(
                                            "{name}: {error}. {} does its job",
                                            replacement.name
                                        )
                                    },
                                ));
                                if !extensions::is_installed(replacement.id)
                                    && !replacement.is_among(&all)
                                {
                                    match extensions::stage_from_store(replacement.id) {
                                        Ok(staged) => items.push(staged),
                                        Err(error) => log::warn!(
                                            "could not get {}: {error}",
                                            replacement.name
                                        ),
                                    }
                                }
                            }
                        }
                    }
                    (items, skipped)
                })
                .await;
            this.update(cx, |this, cx| {
                this.offer = Some(if items.is_empty() {
                    let reason = skipped.first().cloned();
                    Offer::Failed(reason.unwrap_or_else(|| {
                        crate::i18n::t("没有可添加的内容", "nothing to add").into()
                    }))
                } else {
                    Offer::Ready { items, skipped }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn dismiss_offer(&mut self, cx: &mut Context<Self>) {
        self.store_request = None;
        match self.offer.take() {
            Some(Offer::Ready { items, .. }) => items.iter().for_each(extensions::discard),
            Some(Offer::Update { item, .. }) => extensions::discard(&item),
            _ => {}
        }
        cx.notify();
    }

    fn accept_offer(&mut self, cx: &mut Context<Self>) {
        match self.offer.take() {
            Some(Offer::Ready { items, .. }) => self.install(items, true, cx).detach(),
            Some(Offer::Update { item, .. }) => self.apply_update(item, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Puts accepted extensions in place and into the running browser. The
    /// task ends once they all have, with how many did and why the others
    /// did not.
    fn install(
        &mut self,
        items: Vec<Staged>,
        offer_failures: bool,
        cx: &mut Context<Self>,
    ) -> Task<(usize, Vec<String>)> {
        // Whatever these replace goes away quietly: loading over an extension
        // reloads it, where uninstalling first could cost it its data.
        self.disabled
            .retain(|disabled| !items.iter().any(|item| item.target == disabled.info.dir));
        self.installing.extend(
            items
                .iter()
                .map(|item| extensions::folder_key(&item.target)),
        );
        let (main, key) = (self.is_main(), self.key.clone());
        cx.spawn(async move |this, cx| {
            let (mut added, mut failed) = (0, Vec::new());
            // One at a time: an extension starts running as it loads, and
            // needs its host page right away, however long the others take.
            for item in items {
                let key = key.clone();
                let folder = extensions::folder_key(&item.target);
                let name = item.info.name.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let info = extensions::install_for(&item, &key)?;
                        // Chromium loads live into the main profile only.
                        let id = match main {
                            true => Some(gpui_cef::extensions::load(&info.dir)?),
                            false => None,
                        };
                        Ok::<_, String>((id, info))
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if let Some(index) = this.installing.iter().position(|key| *key == folder) {
                        this.installing.remove(index);
                    }
                    // Done with, unless it failed: the store's button says so.
                    if result.is_ok() && this.store_request.as_deref() == Some(folder.as_str()) {
                        this.store_request = None;
                    }
                    let result = result.map(|(id, info)| {
                        // Another profile has it running since launch, so
                        // Chromium has it in this one too, turned off.
                        let id = id.or_else(|| launched_id(&info.dir, cx));
                        (id, this.as_here(info))
                    });
                    match &result {
                        Ok(_) => added += 1,
                        Err(error) => failed.push(crate::i18n::tf(
                            || format!("无法添加 {name}：{}。", error.trim_end_matches('.')),
                            || {
                                format!(
                                    "{name} couldn't be added: {}.",
                                    error.trim_end_matches('.')
                                )
                            },
                        )),
                    }
                    match result {
                        Ok((None, info)) => {
                            this.ask_restart(info.name.clone(), cx);
                            this.disabled.push(Disabled { id: None, info });
                        }
                        Ok((Some(id), info)) => {
                            // Said by whoever asked, as failures are.
                            if offer_failures {
                                this.toast(
                                    crate::i18n::tf(
                                        || format!("已添加 {}", info.name),
                                        || format!("Added {}", info.name),
                                    ),
                                    cx,
                                );
                            }
                            // Beside the address straight away, while
                            // there is room there: else among the bubbles.
                            let key = extensions::folder_key(&info.dir);
                            if !this.pinned.contains(&key) && this.has_room_for_a_pin() {
                                this.toggle_pin(&key, cx);
                            }
                            this.forget_pages_of(&id, cx);
                            // One turned off earlier stays off in Chromium,
                            // however it is loaded again.
                            this.set_enabled_in_chromium(&id, true, cx);
                            this.add(id, info, cx);
                        }
                        Err(error) => {
                            log::error!("could not add an extension: {error}");
                            if this.store_request.as_deref() == Some(folder.as_str()) {
                                this.toast(
                                    crate::i18n::tf(
                                        || format!("无法添加：{error}"),
                                        || format!("Could not add that: {error}"),
                                    ),
                                    cx,
                                );
                            }
                            // Said by whoever asked, when they hear back.
                            if offer_failures {
                                this.offer = Some(Offer::Failed(error));
                            }
                        }
                    }
                    this.send_manage_state(cx);
                    cx.notify();
                })
                .ok();
            }
            (added, failed)
        })
    }

    /// Uninstalls an extension, on or off.
    fn remove(&mut self, key: &str, cx: &mut Context<Self>) {
        let is_it = |dir: &Path| extensions::folder_key(dir) == key;
        let enabled = self.extensions.iter().position(|e| is_it(&e.info.dir));
        let disabled = self.disabled.iter().position(|d| is_it(&d.info.dir));
        let (id, info) = match (enabled, disabled) {
            (Some(index), _) => {
                let extension = self.extensions.remove(index);
                (Some(extension.id), extension.info)
            }
            (None, Some(index)) => {
                let disabled = self.disabled.remove(index);
                (disabled.id, disabled.info)
            }
            (None, None) => return,
        };
        if let Some(id) = &id {
            self.forget_pages_of(id, cx);
        }
        let waiting =
            matches!(&self.offer, Some(Offer::Update { item, .. }) if item.target == info.dir);
        if waiting {
            self.dismiss_offer(cx);
        }
        self.needs_restart.retain(|name| *name != info.name);
        self.refresh_shortcuts(cx);
        self.toast(
            crate::i18n::tf(
                || format!("已移除 {}", info.name),
                || format!("Removed {}", info.name),
            ),
            cx,
        );
        // Other spaces keep theirs: here it only stops.
        if extensions::set_state_in(&info.dir, &self.key, None) > 0 {
            if let Some(id) = &id {
                self.set_enabled_in_chromium(id, false, cx);
            }
            self.send_manage_state(cx);
            cx.notify();
            return;
        }
        if let Some(id) = id.as_ref().filter(|_| !self.is_main()) {
            // Unloading reaches the main profile only.
            self.set_enabled_in_chromium(id, false, cx);
        }
        self.pinned.retain(|pin| pin != key);
        extensions::set_pinned(&self.pinned);
        cx.background_executor()
            .spawn(async move {
                if let Some(id) = id {
                    if let Err(error) = gpui_cef::extensions::unload(&id) {
                        log::warn!("could not unload an extension: {error}");
                    }
                }
                extensions::uninstall(&info.dir);
            })
            .detach();
        self.send_manage_state(cx);
        cx.notify();
    }

    /// Notes an extension that starts once Orbit restarts, and offers to.
    fn ask_restart(&mut self, name: String, cx: &mut Context<Self>) {
        if !self.needs_restart.contains(&name) {
            self.needs_restart.push(name);
        }
        cx.notify();
    }

    /// The pins that show beside the address: see [`shown_pins`].
    pub(super) fn shown_pins(&self) -> Vec<&String> {
        let here = |key: &str| {
            let is_it = |extension: &Extension| extensions::folder_key(&extension.info.dir) == key;
            self.extensions.iter().any(is_it)
        };
        shown_pins(&self.pinned, here)
    }

    pub(super) fn is_pinned(&self, info: &Info) -> bool {
        let key = extensions::folder_key(&info.dir);
        self.shown_pins().into_iter().any(|pin| *pin == key)
    }

    /// Whether another extension can be pinned beside the address.
    fn has_room_for_a_pin(&self) -> bool {
        self.shown_pins().len() < MAX_PINNED
    }

    pub(super) fn set_pin(&mut self, key: &str, pinned: bool, cx: &mut Context<Self>) {
        if pinned
            && !self
                .extensions
                .iter()
                .any(|e| extensions::folder_key(&e.info.dir) == key)
        {
            self.send_manage_state(cx);
            return;
        }
        let currently_pinned = self.shown_pins().into_iter().any(|pin| pin == key);
        if currently_pinned == pinned {
            self.send_manage_state(cx);
            return;
        }
        self.toggle_pin(key, cx);
    }

    pub(super) fn toggle_pin(&mut self, key: &str, cx: &mut Context<Self>) {
        let shown = self.shown_pins().into_iter().any(|pin| pin == key);
        // One kept from before the limit, past it, is not pinned to see:
        // it goes either way, and back on the end if there is room.
        self.pinned.retain(|pin| pin != key);
        if !shown {
            if self.has_room_for_a_pin() {
                self.pinned.push(key.to_string());
            } else {
                let text = crate::i18n::tf(
                    || format!("最多只能固定 {MAX_PINNED} 个扩展程序，请先取消固定一个。"),
                    || format!("Only {MAX_PINNED} extensions can be pinned. Unpin one first."),
                );
                // After this update: gpui holds the window whose press
                // this is out of reach during it.
                let this = cx.entity();
                cx.defer(move |cx| this.update(cx, |hub, cx| hub.toast(text, cx)));
            }
        }
        extensions::set_pinned(&self.pinned);
        self.send_manage_state(cx);
        cx.notify();
    }

    fn toast(&self, text: String, cx: &mut App) {
        if let Some((_, handle)) = self.focused_window(cx) {
            handle
                .update(cx, |this, _, cx| this.show_toast(text, cx))
                .ok();
        }
    }
}

/// An extension, as the Manage Extensions page shows it.
fn manage_entry(info: &Info, pinned: bool) -> Value {
    json!({
        "key": extensions::folder_key(&info.dir),
        "name": info.name,
        "version": info.version,
        "description": info.description,
        "icon": extensions::icon_data_url(info),
        "enabled": info.enabled,
        "pinned": pinned,
        "options": info.options.is_some(),
        "abilities": info.abilities,
    })
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

const MAX_ICON_DATA_BYTES: usize = 128 * 1024;

/// Decodes a `data:image/png;base64,...` icon URL capped at 128 KiB.
fn decode_icon_data_url(data_url: &str) -> Option<Arc<RenderImage>> {
    let b64 = data_url.strip_prefix("data:image/png;base64,")?;
    if b64.is_empty() || b64.len() > MAX_ICON_DATA_BYTES * 4 / 3 + 4 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_ICON_DATA_BYTES {
        return None;
    }
    super::space_preview::decode_disk_preview(&bytes)
}

/// Resolves an in-extension relative icon path, rejecting `..` traversal or
/// paths escaping `ext_dir`, and decodes the image.
fn decode_extension_icon_path(ext_dir: &Path, raw_path: &str) -> Option<Arc<RenderImage>> {
    let trimmed = raw_path.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return None;
    }
    let rel = Path::new(trimmed);
    if rel
        .components()
        .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let canon_dir = ext_dir.canonicalize().ok()?;
    let canon_target = ext_dir.join(rel).canonicalize().ok()?;
    if !canon_target.starts_with(&canon_dir) || !canon_target.is_file() {
        return None;
    }
    let bytes = fs::read(canon_target).ok()?;
    super::space_preview::decode_disk_preview(&bytes)
}

/// A badge color: `[r, g, b, a]`, or `#rgb` / `#rrggbb` text. Color names are
/// allowed too, and left at the default.
fn badge_color(color: &Value) -> Option<u32> {
    if let Some(parts) = color.as_array() {
        let part = |index: usize| {
            parts
                .get(index)
                .and_then(Value::as_u64)
                .unwrap_or(255)
                .min(255) as u32
        };
        return Some(part(0) << 24 | part(1) << 16 | part(2) << 8 | part(3));
    }
    let hex = color.as_str()?.strip_prefix('#')?;
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        3 => {
            let spread = |digit: u32| (digit & 15) * 17;
            Some(spread(value >> 8) << 24 | spread(value >> 4) << 16 | spread(value) << 8 | 0xff)
        }
        6 => Some(value << 8 | 0xff),
        _ => None,
    }
}

/// What happened between two looks at the tabs, as Chrome's events.
fn changes(old: &Snapshot, new: &Snapshot) -> Vec<(&'static str, Value)> {
    let mut events = Vec::new();
    let find = |tabs: &'_ [Value], id: &Value| tabs.iter().find(|tab| tab["id"] == *id).cloned();
    for window in &new.windows {
        if !old.windows.iter().any(|seen| seen["id"] == window["id"]) {
            events.push(("windows.onCreated", json!([window])));
        }
    }
    for tab in &new.tabs {
        let id = &tab["id"];
        let Some(seen) = find(&old.tabs, id) else {
            events.push(("tabs.onCreated", json!([tab])));
            continue;
        };
        let mut change = serde_json::Map::new();
        for key in ["url", "title", "status", "pinned", "audible", "mutedInfo"] {
            if tab[key] != seen[key] {
                change.insert(key.into(), tab[key].clone());
            }
        }
        if !change.is_empty() {
            events.push(("tabs.onUpdated", json!([id, change, tab])));
        }
    }
    for tab in &new.tabs {
        let seen_active = find(&old.tabs, &tab["id"]).is_some_and(|seen| seen["active"] == true);
        if tab["active"] == true && !seen_active {
            events.push((
                "tabs.onActivated",
                json!([{ "tabId": tab["id"], "windowId": tab["windowId"] }]),
            ));
        }
    }
    for tab in &old.tabs {
        if find(&new.tabs, &tab["id"]).is_none() {
            let closing = !new.windows.iter().any(|w| w["id"] == tab["windowId"]);
            events.push((
                "tabs.onRemoved",
                json!([tab["id"], { "windowId": tab["windowId"], "isWindowClosing": closing }]),
            ));
        }
    }
    for window in &old.windows {
        if !new.windows.iter().any(|seen| seen["id"] == window["id"]) {
            events.push(("windows.onRemoved", json!([window["id"]])));
        }
    }
    if old.focused != new.focused {
        events.push(("windows.onFocusChanged", json!([new.focused])));
    }
    events
}

/// An extension's popup: its page, in a borderless window of its own, sized to
/// the page and gone when it loses focus.
struct PopupWindow {
    page: Entity<Webview>,
    anchor: PopupAnchor,
    /// Whether it has faded in: see [`PopupWindow::show`].
    shown: bool,
    _subscriptions: Vec<Subscription>,
}

impl PopupWindow {
    fn new(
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

const POPUP_RADIUS: f32 = 10.;
/// No more extensions than this are pinned beside the address: each takes
/// room from the address itself, and the rest are a hover away.
pub(super) const MAX_PINNED: usize = MAX_TOOLBAR_EXTENSIONS;

/// Which of the pins show: the first few that are extensions `here`, in this
/// profile. Pins are kept for every profile together, and some are from
/// before there was a limit.
fn shown_pins(pinned: &[String], here: impl Fn(&str) -> bool) -> Vec<&String> {
    pinned
        .iter()
        .filter(|key| here(key))
        .take(MAX_PINNED)
        .collect()
}
/// Where "Get Extensions" goes.
const STORE_URL: &str = "https://chromewebstore.google.com/category/extensions";

impl BrowserWindow {
    /// The profile whose extensions this window shows: the tab in front's,
    /// which a favorite may have from another space, or else the space's.
    pub(crate) fn extensions_profile(&self) -> Option<&str> {
        match self
            .active
            .and_then(|id| self.all_tabs().find(|tab| tab.id == id))
        {
            Some(tab) => tab.profile.as_deref(),
            None => self.space().profile.as_deref(),
        }
    }

    /// The hub for [`Self::extensions_profile`], if it has started.
    pub(super) fn space_hub(&self, cx: &App) -> Option<Entity<Hub>> {
        hub_for(self.extensions_profile(), cx)
    }

    /// Starts the extensions of a profile about to be used. Later: this
    /// window is out of reach while it is being updated.
    pub(super) fn start_extensions_for(&self, profile: Option<&str>, cx: &mut App) {
        if let Some(profile) = profile.map(str::to_string) {
            cx.defer(move |cx| Hub::start_for(&profile, cx));
        }
    }

    /// Joins this window to the extensions. Call once, as it opens.
    pub(super) fn attach_extensions(window: &mut Window, cx: &mut Context<Self>) {
        cx.defer_in(window, |this, window, cx| {
            let profile = this.extensions_profile().map(str::to_string);
            Hub::attach(profile, window, cx)
        });
    }

    /// The loaded tabs, as `chrome.tabs` gives them out. A tab that has not
    /// been opened has no page yet, so nothing an extension could act on.
    fn extension_tabs(&self, window_id: i64, ids: &TabIds, cx: &App) -> Vec<Value> {
        self.all_tabs()
            .filter(|tab| tab.webview.is_some())
            .enumerate()
            .filter_map(|(index, tab)| self.tab_info(tab, index, window_id, ids, cx))
            .collect()
    }

    /// Only the pages of the hub's profile: Orbit's own extension there can
    /// only see those, so asking again about the rest would never end.
    fn has_page_without_tab_id(&self, profile: Option<&str>, ids: &TabIds, cx: &App) -> bool {
        let mut here = self
            .all_tabs()
            .filter(|tab| super::profiles::same(tab.profile.as_deref(), profile));
        here.any(|tab| {
            tab.webview.as_ref().is_some_and(|page| {
                page.read(cx)
                    .target_id()
                    .is_some_and(|target| !ids.contains_key(&target))
            })
        })
    }

    /// The id extensions know a page by.
    fn extension_tab_id(page: &Webview, ids: &TabIds) -> Option<i64> {
        ids.get(&page.target_id()?).copied()
    }

    /// The tab whose badges this window shows. The hub cannot find it while
    /// this window renders, as gpui holds a window out of reach during that.
    pub(super) fn tab_for_badges(&self, hub: &Hub, cx: &App) -> Option<i64> {
        Self::extension_tab_id(self.active_webview()?.read(cx), &hub.tab_ids)
    }

    fn tab_info(
        &self,
        tab: &super::Tab,
        index: usize,
        window_id: i64,
        ids: &TabIds,
        cx: &App,
    ) -> Option<Value> {
        let page = tab.webview.as_ref()?.read(cx);
        let active = self.active == Some(tab.id);
        Some(tab_json(
            Self::extension_tab_id(page, ids)?,
            index,
            window_id,
            &tab.url(cx),
            &tab.title(cx),
            active,
            tab.pinned,
            page.is_audio_muted(),
            page.is_loading(),
        ))
    }

    fn extension_tab_info(&self, id: u64, window_id: i64, ids: &TabIds, cx: &App) -> Option<Value> {
        let index = self
            .all_tabs()
            .filter(|tab| tab.webview.is_some())
            .position(|tab| tab.id == id)?;
        let tab = self.all_tabs().find(|tab| tab.id == id)?;
        self.tab_info(tab, index, window_id, ids, cx)
    }

    fn tab_with_extension_id(&self, id: i64, ids: &TabIds, cx: &App) -> Option<u64> {
        self.all_tabs()
            .find(|tab| {
                tab.webview
                    .as_ref()
                    .is_some_and(|page| Self::extension_tab_id(page.read(cx), ids) == Some(id))
            })
            .map(|tab| tab.id)
    }

    /// Opens a tab for an extension, in the background if it asks.
    fn open_extension_tab(
        &mut self,
        url: String,
        profile: Option<String>,
        background: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        // A first run is only its welcome page, with no tabs to switch with:
        // a tab put in front of it, as extensions open theirs when the import
        // adds them, would leave no way back. It waits behind instead, there
        // with the rest once the browser comes in.
        let background = background || self.is_onboarding();
        let id = self.add_tab(url.clone(), String::new(), "world", false);
        // In the extension's profile, whatever the space: that is the only one
        // it can tell the tab's id in, and the call waits for it.
        if let Some(tab) = self.tab_mut(id) {
            tab.profile = profile.clone();
        }
        if background {
            self.load_hidden_when_ready(id, window, cx);
        } else {
            self.activate(id, window, cx);
        }
        id
    }

    /// Whether `id` is the tab a first run shows, its welcome page: with no
    /// tabs or commands to get back to it, nothing but the page itself may
    /// put anything else there.
    pub(super) fn holds_welcome(&self, id: u64) -> bool {
        self.is_onboarding() && self.active == Some(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn update_extension_tab(
        &mut self,
        id: u64,
        url: Option<String>,
        active: bool,
        pinned: Option<bool>,
        muted: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Nor taken somewhere else: see `open_extension_tab`.
        let url = url.filter(|_| !self.holds_welcome(id));
        if let Some(page) = self.tab_mut(id).and_then(|tab| tab.webview.clone()) {
            if let Some(url) = &url {
                page.read(cx).load_url(url);
            }
            if let Some(muted) = muted {
                page.read(cx).set_audio_muted(muted);
            }
        }
        // Nor pinned, which would keep it past the first run.
        let pinned = pinned.filter(|_| !self.holds_welcome(id));
        let is_pinned = self
            .all_tabs()
            .find(|tab| tab.id == id)
            .map(|tab| tab.pinned);
        if pinned.is_some() && pinned != is_pinned {
            self.toggle_pin(id, cx);
        }
        // Not over a first run's welcome page: see `open_extension_tab`.
        if active && !self.is_onboarding() {
            self.activate(id, window, cx);
        }
    }

    /// Offers uBlock Origin Lite.
    pub(super) fn install_ublock_lite(&mut self, cx: &mut Context<Self>) {
        if let Some(hub) = self.space_hub(cx).or_else(|| hub(cx)) {
            hub.update(cx, |hub, cx| hub.install_ublock_lite(cx));
        }
    }

    /// The address of a page in Orbit's own extension, once it has loaded.
    pub(super) fn core_page_base() -> Option<String> {
        extensions::core_base()
    }

    /// Opens the Manage Extensions page.
    pub(super) fn manage_extensions(&mut self, cx: &mut Context<Self>) {
        let Some(hub) = hub(cx) else { return };
        // After this update: the hub reaches back into this window to do it.
        cx.defer(move |cx| {
            hub.update(cx, |hub, cx| {
                if let Some(url) = extensions::page_url("extensions") {
                    hub.open_page(url, cx);
                }
            });
        });
    }

    /// Shows a page in a tab of this window, the one already on it if any.
    ///
    /// Never in an agent's window: the page goes to the person's own window
    /// instead, so an agent never sees or drives Orbit's pages, Manage
    /// Extensions or the saved passwords.
    pub(super) fn show_page(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_agent() {
            cx.defer(move |cx| super::pages::show_outside_private(url, cx));
            return;
        }
        let open = self.all_tabs().find(|tab| tab.url(cx) == url);
        match open.map(|tab| tab.id) {
            Some(id) => self.activate(id, window, cx),
            None => self.open_tab(url, window, cx),
        }
    }

    /// Lets the user pick an extension's folder.
    pub(super) fn load_unpacked(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(crate::i18n::t("添加扩展程序", "Add Extension").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(folders))) = picked.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(hub) = this.space_hub(cx).or_else(|| hub(cx)) {
                    hub.update(cx, |hub, cx| hub.stage_folders(folders, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// A toolbar extension button in the top-right toolbar. Left-click opens
    /// its popup or triggers its action; right-click toggles pinning.
    fn render_toolbar_extension(
        hub_entity: &Entity<Hub>,
        id: String,
        key: String,
        dynamic_icon: Option<Arc<RenderImage>>,
        path: Option<PathBuf>,
        badge: Option<(SharedString, u32)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let symbol: AnyElement = match dynamic_icon {
            Some(image) => img(image).size(px(16.)).into_any_element(),
            None => match path {
                Some(path) => img(path).size(px(16.)).into_any_element(),
                None => icon("puzzle", rgba(colors().text_dim)).into_any_element(),
            },
        };
        let element_id = SharedString::from(format!("pinned-{id}"));
        let name = hub_entity
            .read(cx)
            .extensions
            .iter()
            .find(|extension| extension.id == id)
            .map(|extension| SharedString::from(extension.info.name.clone()))
            .unwrap_or_else(|| SharedString::from(crate::i18n::t("扩展程序", "Extension")));
        let press = {
            let hub = hub_entity.clone();
            cx.listener(move |_this, _event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                let bounds = window.bounds();
                let anchor = PopupAnchor::for_window(
                    window,
                    cx,
                    bounds.origin.x + bounds.size.width - px(SIDEBAR_PAD_X),
                    bounds.origin.y + px(crate::browser::top_tabs::toolbar_anchor_base_y() + 4.),
                    true,
                );
                let (hub, id) = (hub.clone(), id.clone());
                cx.defer(move |cx| hub.update(cx, |hub, cx| hub.press(&id, anchor, cx)));
            })
        };
        div()
            .id(element_id)
            .role(Role::Button)
            .aria_label(name)
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(7.))
            .bg(rgba(colors().glass))
            .border_1()
            .border_color(rgba(colors().stroke))
            .cursor_pointer()
            .hover(|style| {
                style
                    .bg(rgba(colors().glass_hover))
                    .border_color(rgba(ring_active()))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, {
                let hub = hub_entity.clone();
                move |_, _, cx| {
                    cx.stop_propagation();
                    hub.update(cx, |hub, cx| hub.toggle_pin(&key, cx));
                }
            })
            .on_click(press)
            .child(symbol)
            .children(badge.map(|(text, color)| badge_mark(text, color)))
    }

    /// Top-right toolbar extensions cluster: directly shows pinned extensions
    /// (or automatically up to 5 installed extensions when none are pinned),
    /// paired with an always-visible puzzle button that opens Manage Extensions.
    pub(super) fn render_extensions_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_private() || self.is_agent() {
            return div().id("extensions-button");
        }
        let mut buttons = Vec::new();
        if let Some(hub_entity) = self.space_hub(cx) {
            let hub = hub_entity.read(cx);
            let tab = self.tab_for_badges(hub, cx);
            let visible = select_toolbar_indices(
                hub.extensions.len(),
                |idx| hub.is_pinned(&hub.extensions[idx].info),
                MAX_TOOLBAR_EXTENSIONS,
            );
            let shown: Vec<_> = visible
                .into_iter()
                .map(|idx| {
                    let extension = &hub.extensions[idx];
                    let badge = hub
                        .badge(&extension.id, tab)
                        .map(|badge| (SharedString::from(badge.text.clone()), badge.color));
                    let dynamic_icon = hub.dynamic_icon(&extension.id, tab);
                    (
                        extension.id.clone(),
                        extensions::folder_key(&extension.info.dir),
                        dynamic_icon,
                        extension.info.icon.clone(),
                        badge,
                    )
                })
                .collect();
            for (id, key, dynamic_icon, path, badge) in shown {
                buttons.push(Self::render_toolbar_extension(
                    &hub_entity,
                    id,
                    key,
                    dynamic_icon,
                    path,
                    badge,
                    cx,
                ));
            }
        }
        let open = self.is_extensions_popover_open();
        let puzzle_button = div()
            .id("extensions-stand-in")
            .role(Role::Button)
            .aria_label(crate::i18n::t("扩展程序", "Extensions"))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded_full()
            .bg(rgba(if open {
                pill_active_bg()
            } else {
                colors().glass
            }))
            .border_1()
            .border_color(rgba(if open { ring_active() } else { colors().stroke }))
            .cursor_pointer()
            .hover(|style| {
                style
                    .bg(rgba(colors().glass_hover))
                    .border_color(rgba(ring_active()))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.manage_extensions(cx);
                }),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.toggle_extensions_popover(window, cx);
            }))
            .child(icon("puzzle", rgba(colors().text_dim)));

        div()
            .id("extensions-button")
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .on_click(|_, _, cx| cx.stop_propagation())
            .children(buttons)
            .child(puzzle_button)
    }

    /// A strip above the page, on the way to adding an extension. On a Chrome
    /// Web Store page it offers that extension: the store's own button only
    /// works in Chrome.
    pub(super) fn render_extension_offer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let hub_entity = self.space_hub(cx)?;
        let hub = hub_entity.read(cx);
        // A store page's own offer: its button and prompt say all of it.
        if hub.store_request.is_some() && hub.offer.is_some() {
            return None;
        }
        let button = |id: &'static str, label: &'static str, primary: bool| {
            super::notice::button(id, label, primary)
        };
        let dismiss = {
            let hub = hub_entity.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                hub.update(cx, |hub, cx| hub.dismiss_offer(cx));
            }
        };
        let (message, buttons): (String, Vec<AnyElement>) = match &hub.offer {
            Some(Offer::Fetching) => (
                crate::i18n::t("正在准备扩展程序…", "Getting the extension ready…").into(),
                Vec::new(),
            ),
            Some(Offer::Failed(error)) => (
                crate::i18n::tf(
                    || format!("无法添加：{error}"),
                    || format!("Could not add that: {error}"),
                ),
                vec![
                    button("offer-dismiss", crate::i18n::t("关闭", "Dismiss"), false)
                        .on_click(dismiss)
                        .into_any_element(),
                ],
            ),
            Some(offer @ (Offer::Ready { .. } | Offer::Update { .. })) => {
                let accept = {
                    let hub = hub_entity.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        hub.update(cx, |hub, cx| hub.accept_offer(cx));
                    }
                };
                let (message, label) = match offer {
                    Offer::Ready { items, skipped } => (
                        describe_offer(items, skipped),
                        crate::i18n::t("添加", "Add"),
                    ),
                    Offer::Update { item, gained } => (
                        crate::i18n::tf(
                            || {
                                format!(
                                    "要更新 {} 吗？它现在可以{}。",
                                    item.info.name,
                                    gained.join("、")
                                )
                            },
                            || {
                                format!(
                                    "Update {}? It can now {}.",
                                    item.info.name,
                                    gained.join(", ")
                                )
                            },
                        ),
                        crate::i18n::t("更新", "Update"),
                    ),
                    _ => (String::new(), crate::i18n::t("添加", "Add")),
                };
                (
                    message,
                    vec![
                        button("offer-cancel", crate::i18n::t("取消", "Cancel"), false)
                            .on_click(dismiss)
                            .into_any_element(),
                        button("offer-add", label, true)
                            .on_click(accept)
                            .into_any_element(),
                    ],
                )
            }
            None if !hub.needs_restart.is_empty() => {
                let restart = |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| relaunch(cx);
                (
                    crate::i18n::tf(
                        || {
                            format!(
                                "重启 {} 以在此空间中启动 {}。您的标签页将会恢复。",
                                crate::brand::SHORT_NAME,
                                names_list(&hub.needs_restart)
                            )
                        },
                        || {
                            format!(
                                "Restart {} to start {} in this space. Your tabs come back.",
                                crate::brand::SHORT_NAME,
                                names_list(&hub.needs_restart)
                            )
                        },
                    ),
                    vec![
                        button("offer-restart", crate::i18n::t("重启", "Restart"), true)
                            .on_click(restart)
                            .into_any_element(),
                    ],
                )
            }
            // A store page asks with its own button: see `store_page`.
            None => return None,
        };
        Some(
            super::notice::card(
                "extension-offer",
                "puzzle",
                super::notice::text(message, None),
                buttons,
            )
            .into_any_element(),
        )
    }
}

/// Names as a sentence lists them: "A", "A and B", "A, B and C".
fn names_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => crate::i18n::tf(
            || format!("{} 和 {last}", rest.join("、")),
            || format!("{} and {last}", rest.join(", ")),
        ),
    }
}

/// A badge on the corner of a button.
fn badge_mark(text: SharedString, color: u32) -> impl IntoElement {
    div()
        .absolute()
        .top(px(-2.))
        .right(px(-3.))
        .px(px(3.))
        .rounded(px(4.))
        .bg(rgba(color))
        .text_color(rgba(0xffffffff))
        .text_size(px(9.))
        .font_weight(FontWeight::MEDIUM)
        .child(text)
}

/// What the install prompt says: what is being added, what it can do, and
/// what is being left behind.
fn describe_offer(items: &[Staged], skipped: &[String]) -> String {
    let mut text = match items {
        [item] => {
            let abilities = &item.info.abilities;
            if abilities.is_empty() {
                crate::i18n::tf(
                    || format!("要添加 {} 吗？", item.info.name),
                    || format!("Add {}?", item.info.name),
                )
            } else {
                crate::i18n::tf(
                    || {
                        format!(
                            "要添加 {} 吗？它可以{}。",
                            item.info.name,
                            abilities.join("、")
                        )
                    },
                    || format!("Add {}? It can {}.", item.info.name, abilities.join(", ")),
                )
            }
        }
        items => {
            let names: Vec<_> = items.iter().map(|item| item.info.name.as_str()).collect();
            let mut abilities: Vec<_> = items
                .iter()
                .flat_map(|item| item.info.abilities.iter().copied())
                .collect();
            abilities.sort_unstable();
            abilities.dedup();
            crate::i18n::tf(
                || {
                    format!(
                        "要添加 {} 个扩展程序（{}）吗？它们合计可以{}。",
                        items.len(),
                        names.join("、"),
                        abilities.join("、")
                    )
                },
                || {
                    format!(
                        "Add {} extensions: {}? Together they can {}.",
                        items.len(),
                        names.join(", "),
                        abilities.join(", ")
                    )
                },
            )
        }
    };
    if !skipped.is_empty() {
        text.push_str(&crate::i18n::tf(
            || format!(" 无法添加 {}。", skipped.join("；")),
            || format!(" Can't add {}.", skipped.join("; ")),
        ));
    }
    text
}

const MAX_TOOLBAR_EXTENSIONS: usize = 5;

/// Picks up to `max` extension indices for direct display in the top-right
/// toolbar: prefers explicitly pinned extensions when any exist, otherwise
/// automatically surfaces the first `max` installed extensions.
fn select_toolbar_indices(
    total: usize,
    is_pinned: impl Fn(usize) -> bool,
    max: usize,
) -> Vec<usize> {
    let pinned: Vec<usize> = (0..total).filter(|&i| is_pinned(i)).take(max).collect();
    if !pinned.is_empty() {
        return pinned;
    }
    (0..total).take(max).collect()
}

fn extension_json(
    key: &str,
    chromium_id: Option<&str>,
    info: &extensions::Info,
    enabled: bool,
    pinned: bool,
    detail: bool,
) -> Value {
    let mut obj = json!({
        "id": key,
        "chromium_id": chromium_id,
        "name": info.name,
        "version": info.version,
        "description": info.description,
        "enabled": enabled,
        "pinned": pinned,
    });
    if detail {
        obj["popup"] = json!(info.popup);
        obj["side_panel"] = json!(info.side_panel);
        obj["options"] = json!(info.options);
        obj["abilities"] = json!(info.abilities);
        obj["reach"] = json!(info.reach);
    }
    obj
}

fn hub_find_key(hub: &Hub, id: &str, include_disabled: bool) -> Option<(String, bool)> {
    for ext in &hub.extensions {
        let key = extensions::folder_key(&ext.info.dir);
        if key == id || ext.id == id {
            return Some((key, hub.is_pinned(&ext.info)));
        }
    }
    if include_disabled {
        for ext in &hub.disabled {
            let key = extensions::folder_key(&ext.info.dir);
            if key == id || ext.id.as_deref() == Some(id) {
                return Some((key, false));
            }
        }
    }
    None
}

impl BrowserWindow {
    pub(crate) fn agent_extensions_list(&self, cx: &App) -> Vec<Value> {
        if let Some(hub) = self.space_hub(cx) {
            let hub = hub.read(cx);
            let mut out = Vec::with_capacity(hub.extensions.len() + hub.disabled.len());
            for ext in &hub.extensions {
                let key = extensions::folder_key(&ext.info.dir);
                out.push(extension_json(
                    &key,
                    Some(&ext.id),
                    &ext.info,
                    true,
                    hub.is_pinned(&ext.info),
                    false,
                ));
            }
            for ext in &hub.disabled {
                let key = extensions::folder_key(&ext.info.dir);
                out.push(extension_json(
                    &key,
                    ext.id.as_deref(),
                    &ext.info,
                    false,
                    false,
                    false,
                ));
            }
            return out;
        }
        let pins = extensions::pinned();
        let profile = self
            .extensions_profile()
            .unwrap_or(extensions::MAIN_PROFILE);
        extensions::installed_dirs()
            .into_iter()
            .filter_map(|dir| {
                let info = extensions::info(&dir).ok()?;
                let key = extensions::folder_key(&dir);
                let enabled = extensions::state_in(&dir, profile).unwrap_or(info.enabled);
                Some(extension_json(
                    &key,
                    None,
                    &info,
                    enabled,
                    pins.iter().any(|p| p == &key),
                    false,
                ))
            })
            .collect()
    }

    pub(crate) fn agent_extension_info(&self, id: &str, cx: &App) -> Option<Value> {
        if let Some(hub) = self.space_hub(cx) {
            let hub = hub.read(cx);
            for ext in &hub.extensions {
                let key = extensions::folder_key(&ext.info.dir);
                if key == id || ext.id == id {
                    return Some(extension_json(
                        &key,
                        Some(&ext.id),
                        &ext.info,
                        true,
                        hub.is_pinned(&ext.info),
                        true,
                    ));
                }
            }
            for ext in &hub.disabled {
                let key = extensions::folder_key(&ext.info.dir);
                if key == id || ext.id.as_deref() == Some(id) {
                    return Some(extension_json(
                        &key,
                        ext.id.as_deref(),
                        &ext.info,
                        false,
                        false,
                        true,
                    ));
                }
            }
            return None;
        }
        let dir = extensions::installed_dirs()
            .into_iter()
            .find(|dir| extensions::folder_key(dir) == id)?;
        let info = extensions::info(&dir).ok()?;
        let key = extensions::folder_key(&dir);
        let profile = self
            .extensions_profile()
            .unwrap_or(extensions::MAIN_PROFILE);
        let enabled = extensions::state_in(&dir, profile).unwrap_or(info.enabled);
        let pinned = extensions::pinned().iter().any(|p| p == &key);
        Some(extension_json(&key, None, &info, enabled, pinned, true))
    }

    pub(crate) fn agent_extension_set_enabled(
        &self,
        id: &str,
        enabled: bool,
        cx: &mut App,
    ) -> Result<(), String> {
        if let Some(hub) = self.space_hub(cx) {
            let resolved_key = hub_find_key(hub.read(cx), id, true)
                .map(|(k, _)| k)
                .ok_or_else(|| format!("Extension {id:?} not found."))?;
            hub.update(cx, |hub, cx| {
                if enabled {
                    hub.enable(&resolved_key, cx);
                } else {
                    hub.disable(&resolved_key, cx);
                }
            });
            return Ok(());
        }
        let dir = extensions::installed_dirs()
            .into_iter()
            .find(|dir| extensions::folder_key(dir) == id)
            .ok_or_else(|| format!("Extension {id:?} not found."))?;
        let profile = self
            .extensions_profile()
            .unwrap_or(extensions::MAIN_PROFILE);
        extensions::set_state_in(&dir, profile, Some(enabled));
        Ok(())
    }

    pub(crate) fn agent_extension_pin(
        &self,
        id: &str,
        pinned: bool,
        cx: &mut App,
    ) -> Result<(), String> {
        if let Some(hub) = self.space_hub(cx) {
            let (resolved_key, currently_pinned) = hub_find_key(hub.read(cx), id, false)
                .ok_or_else(|| format!("Enabled extension {id:?} not found for pinning."))?;
            if currently_pinned != pinned {
                hub.update(cx, |hub, cx| hub.toggle_pin(&resolved_key, cx));
            }
            return Ok(());
        }
        let dir = extensions::installed_dirs()
            .into_iter()
            .find(|dir| extensions::folder_key(dir) == id)
            .ok_or_else(|| format!("Extension {id:?} not found."))?;
        let key = extensions::folder_key(&dir);
        let mut pins = extensions::pinned();
        pins.retain(|p| p != &key);
        if pinned {
            if pins.len() >= MAX_PINNED {
                return Err(format!(
                    "Only {MAX_PINNED} extensions can be pinned. Unpin one first."
                ));
            }
            pins.push(key);
        }
        extensions::set_pinned(&pins);
        Ok(())
    }
}

/// Argument list for `action.onClicked(tab)`, omitted when no active tab exists.
fn action_clicked_args(tab: Option<Value>) -> Option<Value> {
    tab.map(|tab| json!([tab]))
}

/// Argument list for events with an optional trailing `tab?` parameter, omitting
/// the second element when `tab` is `None` so JS listeners see `undefined` rather
/// than `null`.
fn optional_tab_event_args(first: Value, tab: Option<Value>) -> Value {
    match tab {
        Some(tab) => json!([first, tab]),
        None => json!([first]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_few_pins_that_are_here_show() {
        let pinned: Vec<String> = ["a", "gone", "b", "c", "d", "e", "f"]
            .map(String::from)
            .into();
        let shown = shown_pins(&pinned, |key| key != "gone");
        assert_eq!(shown, ["a", "b", "c", "d", "e"]);
        assert_eq!(shown.len(), MAX_PINNED);
        assert!(shown_pins(&pinned, |_| false).is_empty());
    }

    #[test]
    fn manage_entry_includes_pinned_state() {
        let info = Info {
            dir: PathBuf::from("/tmp/ext-one"),
            name: "One".into(),
            version: "1.0".into(),
            description: "Desc".into(),
            enabled: true,
            icon: None,
            popup: None,
            side_panel: None,
            options: None,
            abilities: Vec::new(),
            reach: Vec::new(),
            access: Access::default(),
            commands: Vec::new(),
            oauth2: None,
        };
        assert_eq!(manage_entry(&info, true)["pinned"], Value::Bool(true));
        assert_eq!(manage_entry(&info, false)["pinned"], Value::Bool(false));
    }

    fn tab(id: i64, active: bool, title: &str) -> Value {
        json!({ "id": id, "windowId": 1, "active": active, "title": title, "url": "https://a/" })
    }

    fn snapshot(tabs: Vec<Value>) -> Snapshot {
        Snapshot {
            tabs,
            windows: vec![json!({ "id": 1 })],
            focused: 1,
        }
    }

    fn names(events: &[(&'static str, Value)]) -> Vec<&'static str> {
        events.iter().map(|(name, _)| *name).collect()
    }

    #[test]
    fn a_new_tab_is_created_and_then_activated() {
        let old = snapshot(vec![tab(1, true, "a")]);
        let new = snapshot(vec![tab(1, false, "a"), tab(2, true, "b")]);
        assert_eq!(
            names(&changes(&old, &new)),
            ["tabs.onCreated", "tabs.onActivated"]
        );
    }

    #[test]
    fn a_title_change_says_what_changed() {
        let old = snapshot(vec![tab(1, true, "a")]);
        let new = snapshot(vec![tab(1, true, "b")]);
        let events = changes(&old, &new);
        assert_eq!(names(&events), ["tabs.onUpdated"]);
        assert_eq!(events[0].1[0], 1);
        assert_eq!(events[0].1[1], json!({ "title": "b" }));
    }

    #[test]
    fn a_closed_tab_is_removed() {
        let old = snapshot(vec![tab(1, true, "a"), tab(2, false, "b")]);
        let new = snapshot(vec![tab(1, true, "a")]);
        let events = changes(&old, &new);
        assert_eq!(names(&events), ["tabs.onRemoved"]);
        assert_eq!(events[0].1[1]["isWindowClosing"], false);
    }

    #[test]
    fn nothing_changed_is_no_events() {
        let same = snapshot(vec![tab(1, true, "a")]);
        assert!(changes(&same, &same).is_empty());
    }

    #[test]
    fn badge_colors_come_in_every_shape() {
        assert_eq!(badge_color(&json!([1, 2, 3, 4])), Some(0x01020304));
        assert_eq!(badge_color(&json!("#ff0000")), Some(0xff0000ff));
        assert_eq!(badge_color(&json!("#f00")), Some(0xff0000ff));
        assert_eq!(badge_color(&json!("red")), None);
    }

    #[test]
    fn a_call_is_read_whatever_was_sent() {
        assert_eq!(
            parse_call(r#"{"id":"a:1","method":"state","args":[1]}"#),
            Some(Call {
                id: "a:1".into(),
                method: "state".into(),
                args: vec![json!(1)],
            })
        );
        // Without its arguments, as anything posting to the channel can send.
        assert_eq!(
            parse_call(r#"{"id":"a","method":"action.set"}"#)
                .unwrap()
                .args,
            Vec::<Value>::new()
        );
        assert_eq!(
            parse_call(r#"{"id":"a","method":"x","args":"nope"}"#)
                .unwrap()
                .args,
            Vec::<Value>::new()
        );
        assert_eq!(parse_call("not json"), None);
        assert_eq!(parse_call(r#"{"method":"state"}"#), None);
        assert_eq!(parse_call(r#"{"id":1,"method":"state"}"#), None);
        assert_eq!(parse_call(r#"{"id":"a"}"#), None);
        assert_eq!(parse_call("[]"), None);
        let long = format!(
            r#"{{"id":"{}","method":"state"}}"#,
            "x".repeat(MAX_CALL_ID + 1)
        );
        assert_eq!(parse_call(&long), None);
    }

    #[test]
    fn names_read_as_a_sentence() {
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            let names =
                |list: &[&str]| names_list(&list.iter().map(|n| n.to_string()).collect::<Vec<_>>());
            assert_eq!(names(&["1Password"]), "1Password");
            assert_eq!(names(&["A", "B"]), "A and B");
            assert_eq!(names(&["A", "B", "C"]), "A, B and C");
        });
    }

    #[test]
    fn a_badge_color_stays_a_color() {
        assert_eq!(badge_color(&json!([999, 0, 0, 9999])), Some(0xff0000ff));
    }

    #[test]
    fn toolbar_extensions_auto_surface_installed_or_prefer_pinned() {
        assert_eq!(select_toolbar_indices(0, |_| false, 5), Vec::<usize>::new());
        assert_eq!(select_toolbar_indices(3, |_| false, 5), vec![0, 1, 2]);
        assert_eq!(select_toolbar_indices(7, |_| false, 5), vec![0, 1, 2, 3, 4]);
        assert_eq!(
            select_toolbar_indices(6, |i| i == 2 || i == 4, 5),
            vec![2, 4]
        );
    }

    #[test]
    fn set_icon_rejects_path_traversal_and_resolves_inside_extension_dir() {
        const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let png_bytes = base64::engine::general_purpose::STANDARD
            .decode(TINY_PNG_B64)
            .unwrap();
        let root = std::env::temp_dir().join(format!("orbit-ext-icon-test-{}", std::process::id()));
        let ext_dir = root.join("ext");
        let icons_dir = ext_dir.join("icons");
        fs::create_dir_all(&icons_dir).unwrap();
        fs::write(icons_dir.join("active.png"), &png_bytes).unwrap();
        fs::write(root.join("secret.png"), &png_bytes).unwrap();

        assert!(decode_extension_icon_path(&ext_dir, "icons/active.png").is_some());
        assert!(decode_extension_icon_path(&ext_dir, "/icons/active.png").is_some());
        assert!(decode_extension_icon_path(&ext_dir, "../secret.png").is_none());
        assert!(decode_extension_icon_path(&ext_dir, "icons/../../secret.png").is_none());
        assert!(decode_extension_icon_path(&ext_dir, "..\\secret.png").is_none());
        assert!(decode_extension_icon_path(&ext_dir, "icons/missing.png").is_none());
        assert!(decode_extension_icon_path(&ext_dir, "").is_none());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn set_icon_decodes_png_data_url_and_caps_at_128_kib() {
        const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let valid = format!("data:image/png;base64,{TINY_PNG_B64}");
        assert!(decode_icon_data_url(&valid).is_some());

        assert!(decode_icon_data_url("data:image/svg+xml;base64,PHN2Zz4=").is_none());
        assert!(decode_icon_data_url("data:image/png;base64,not-valid-b64!").is_none());

        let oversized =
            base64::engine::general_purpose::STANDARD.encode(vec![0u8; MAX_ICON_DATA_BYTES + 1]);
        assert!(decode_icon_data_url(&format!("data:image/png;base64,{oversized}")).is_none());
    }

    #[test]
    fn windows_update_parses_and_clamps_bounds_focus_and_state() {
        let current = Bounds {
            origin: point(px(100.), px(200.)),
            size: size(px(500.), px(600.)),
        };
        let clamped = windows::parse_window_update(
            &json!({
                "focused": true,
                "state": "normal",
                "left": -99999,
                "top": 99999,
                "width": 50,
                "height": 99999
            }),
            current,
        );
        assert!(clamped.focus);
        assert_eq!(clamped.state, Some(windows::WindowStateUpdate::Normal));
        assert_eq!(clamped.origin, Some(point(px(-3840.), px(2160.))));
        assert_eq!(clamped.size, Some(size(px(200.), px(2160.))));

        let partial = windows::parse_window_update(
            &json!({
                "state": "fullscreen",
                "width": 1280
            }),
            current,
        );
        assert!(!partial.focus);
        assert_eq!(partial.state, Some(windows::WindowStateUpdate::Fullscreen));
        assert_eq!(partial.origin, None);
        assert_eq!(partial.size, Some(size(px(1280.), px(600.))));

        let non_finite = windows::parse_window_update(
            &json!({
                "state": "minimized",
                "width": "bad",
                "left": null
            }),
            current,
        );
        assert_eq!(
            non_finite.state,
            Some(windows::WindowStateUpdate::Minimized)
        );
        assert_eq!(non_finite.origin, None);
        assert_eq!(non_finite.size, None);
    }

    #[test]
    fn action_clicked_args_omits_missing_tab_and_wraps_present_tab() {
        assert_eq!(action_clicked_args(None), None);
        let tab = json!({ "id": 42, "windowId": 1 });
        assert_eq!(action_clicked_args(Some(tab.clone())), Some(json!([tab])));
    }

    #[test]
    fn optional_tab_event_args_omits_tab_when_none_and_includes_when_some() {
        let first = json!("open-panel");
        assert_eq!(
            optional_tab_event_args(first.clone(), None),
            json!(["open-panel"])
        );

        let tab = json!({ "id": 7, "windowId": 2 });
        assert_eq!(
            optional_tab_event_args(first, Some(tab.clone())),
            json!(["open-panel", tab])
        );
    }

    fn test_anchor(
        anchor_x: f32,
        anchor_y: f32,
        align_right: bool,
        work_area: Bounds<Pixels>,
    ) -> PopupAnchor {
        PopupAnchor {
            anchor_x: px(anchor_x),
            anchor_y: px(anchor_y),
            align_right,
            display_id: None,
            work_area,
        }
    }

    #[test]
    fn compute_popup_bounds_right_edge_window() {
        // 1280x832 window on 1440x900 display, 316x476 popup right-aligned to toolbar.
        let work_area = Bounds {
            origin: point(px(0.), px(25.)),
            size: size(px(1440.), px(832.)),
        };
        let anchor = test_anchor(
            1280. - SIDEBAR_PAD_X,
            25. + TITLEBAR_HEIGHT + 4.,
            true,
            work_area,
        );
        let bounds = compute_popup_bounds(anchor, size(px(316.), px(476.)));
        assert_eq!(bounds.size, size(px(316.), px(476.)));
        assert_eq!(bounds.origin.x, px(1280. - SIDEBAR_PAD_X - 316.));
        assert_eq!(bounds.origin.y, px(25. + TITLEBAR_HEIGHT + 4.));
    }

    #[test]
    fn compute_popup_bounds_extensions_popover_anchor() {
        let work_area = Bounds {
            origin: point(px(0.), px(25.)),
            size: size(px(1280.), px(800.)),
        };
        let anchor = test_anchor(
            1280. - SIDEBAR_PAD_X,
            25. + TITLEBAR_HEIGHT + 4.,
            true,
            work_area,
        );
        let bounds = compute_popup_bounds(anchor, size(px(360.), px(420.)));
        assert!(f32::from(bounds.origin.x) >= POPUP_MARGIN);
        assert!(f32::from(bounds.origin.x + bounds.size.width) <= 1280. - POPUP_MARGIN);
        assert_eq!(bounds.origin.x, px(1280. - SIDEBAR_PAD_X - 360.));
    }

    #[test]
    fn compute_popup_bounds_dynamic_expand_and_shrink() {
        let work_area = Bounds {
            origin: point(px(0.), px(25.)),
            size: size(px(1440.), px(850.)),
        };
        let anchor = test_anchor(1270., 67., true, work_area);

        let initial = compute_popup_bounds(anchor, size(px(316.), px(300.)));
        assert_eq!(initial.size, size(px(316.), px(300.)));
        assert_eq!(initial.origin.x, px(1270. - 316.));

        let expanded = compute_popup_bounds(anchor, size(px(600.), px(500.)));
        assert_eq!(expanded.size, size(px(600.), px(500.)));
        assert_eq!(expanded.origin.x, px(1270. - 600.));

        let shrunk = compute_popup_bounds(anchor, size(px(316.), px(240.)));
        assert_eq!(shrunk.size, size(px(316.), px(240.)));
        assert_eq!(shrunk.origin.x, px(1270. - 316.));
    }

    #[test]
    fn compute_popup_bounds_bottom_and_dock_clamping() {
        // Dock takes bottom 70px -> work_area bottom is 830.
        let work_area = Bounds {
            origin: point(px(0.), px(25.)),
            size: size(px(1440.), px(805.)),
        };
        // Remaining below y=500 is 830 - 8 - 500 = 322 (>= 160), so height clamps to 322 without shifting y.
        let anchor_mid = test_anchor(1200., 500., true, work_area);
        let clamped = compute_popup_bounds(anchor_mid, size(px(360.), px(500.)));
        assert_eq!(clamped.origin.y, px(500.));
        assert_eq!(clamped.size.height, px(322.));

        // Remaining below y=750 is 830 - 8 - 750 = 72 (< 160), so y shifts upward within work_area.
        let anchor_low = test_anchor(1200., 750., true, work_area);
        let shifted = compute_popup_bounds(anchor_low, size(px(360.), px(400.)));
        assert!(f32::from(shifted.origin.y) >= 25. + POPUP_MARGIN);
        assert!(f32::from(shifted.origin.y + shifted.size.height) <= 830. - POPUP_MARGIN);
        assert!(f32::from(shifted.size.height) >= POPUP_MIN_USABLE_HEIGHT);
    }

    #[test]
    fn compute_popup_bounds_narrow_and_short_screen() {
        let work_area = Bounds {
            origin: point(px(0.), px(25.)),
            size: size(px(320.), px(220.)),
        };
        let anchor = test_anchor(310., 60., true, work_area);
        let bounds = compute_popup_bounds(anchor, size(px(500.), px(500.)));
        assert_eq!(bounds.size.width, px(320. - 2. * POPUP_MARGIN));
        assert!(f32::from(bounds.size.height) <= 220. - 2. * POPUP_MARGIN);
        assert!(f32::from(bounds.origin.x) >= POPUP_MARGIN);
        assert!(f32::from(bounds.origin.y) >= 25. + POPUP_MARGIN);
    }

    #[test]
    fn compute_popup_bounds_nonzero_visible_bounds_origin() {
        // Secondary display or left-side Dock: visible_bounds.origin = (70, 38).
        let work_area = Bounds {
            origin: point(px(70.), px(38.)),
            size: size(px(1200.), px(780.)),
        };
        let anchor = test_anchor(90., 70., true, work_area);
        let bounds = compute_popup_bounds(anchor, size(px(300.), px(200.)));
        assert_eq!(bounds.origin.x, px(70. + POPUP_MARGIN));
        assert_eq!(bounds.origin.y, px(70.));
    }

    #[test]
    fn compute_popup_bounds_fullscreen_display_bounds() {
        // Fullscreen uses display.bounds() starting at (0, 0).
        let work_area = Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1440.), px(900.)),
        };
        let anchor = test_anchor(1440. - SIDEBAR_PAD_X, TITLEBAR_HEIGHT + 4., true, work_area);
        let bounds = compute_popup_bounds(anchor, size(px(360.), px(500.)));
        assert_eq!(bounds.origin.x, px(1440. - SIDEBAR_PAD_X - 360.));
        assert_eq!(bounds.origin.y, px(TITLEBAR_HEIGHT + 4.));
    }

    #[test]
    fn compute_popup_bounds_scales_with_zoom_factor() {
        let work_area = Bounds {
            origin: point(px(0.), px(25.)),
            size: size(px(1440.), px(832.)),
        };
        let anchor = test_anchor(1270., 67., true, work_area);
        let zoom = 1.5_f32;
        let bounds = compute_popup_bounds(anchor, size(px(300. * zoom), px(200. * zoom)));
        assert_eq!(bounds.size, size(px(450.), px(300.)));
        assert_eq!(bounds.origin.x, px(1270. - 450.));
    }

    #[test]
    fn popup_matches_window_checks_window_id() {
        let first = WindowId::from(1);
        let second = WindowId::from(2);
        assert!(!popup_matches_window(None, first));
        assert!(popup_matches_window(Some(first), first));
        assert!(!popup_matches_window(Some(second), first));
        assert!(popup_matches_window(Some(second), second));
    }
}
