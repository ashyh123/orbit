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

mod hub;
mod hub_api;
mod hub_events;
mod install_prompt;
mod menus;
mod popover;
mod popup;
mod side_panel;
mod store_page;
mod toolbar;
mod types;
mod updates;
mod windows;

#[cfg(test)]
mod tests;

pub(super) use self::menus::context_menu_items;
pub(super) use self::popover::ExtensionsPopover;
pub(super) use self::side_panel::{
    extension_panel_drag_width, extension_panel_max_width, PANEL_DEFAULT_WIDTH, PANEL_MAX_WIDTH,
    PANEL_MIN_WIDTH,
};
pub(super) use self::store_page::{StorePages, PREFIX as STORE_PREFIX};
pub(super) use self::toolbar::MAX_PINNED;
pub(in crate::browser) use self::types::PopupAnchor;
pub(super) use self::types::{
    attach_popup, optional_tab_event_args, popup_window_options, tab_json, Badge, Outcome,
    ScopedMap, Snapshot, Waiting,
};

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Entity, Global, Keystroke, Pixels, RenderImage, Subscription, Task, WindowHandle,
};
use gpui_cef::Webview;

use self::{
    side_panel::{PanelKey, SidePanel},
    types::{same_path, Call, Disabled, Extension, Later, Offer, OpenPopup, TabIds},
    windows::PageWindow,
};
use super::BrowserWindow;
use crate::extensions::{self, commands::Command};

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
