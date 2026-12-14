//! Core types, constants, and pure helpers for runtime extensions.

use std::{
    collections::HashMap,
    fs,
    path::{Component, Path},
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use gpui::{
    point, px, size, App, Bounds, Context, DisplayId, Entity, FocusHandle, Pixels, RenderImage,
    Size, Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowId,
    WindowKind, WindowOptions,
};
use gpui_cef::Webview;
use serde_json::{json, Value};

use super::popup::PopupWindow;
use crate::browser::BrowserWindow;
use crate::extensions::{self, Info, Staged};

/// What the popup's size reports start with, among its messages.
pub(super) const POPUP_SIZE_PREFIX: &str = "orbit-popup-size:";
/// How long a popup stays hidden waiting to hear its size.
pub(super) const POPUP_SHOW_ANYWAY: Duration = Duration::from_millis(600);
/// The limits Chrome holds extension popups to.
pub(super) const POPUP_MIN: f32 = 25.;
pub(super) const POPUP_MAX_WIDTH: f32 = 800.;
pub(super) const POPUP_MAX_HEIGHT: f32 = 600.;
/// A click on the button of an open popup first closes it by taking focus;
/// for this long afterwards the click is not read as asking for it again.
pub(super) const POPUP_REOPEN_GUARD: Duration = Duration::from_millis(300);
/// How long tab changes gather before extensions hear of them.
pub(super) const SYNC_DELAY: Duration = Duration::from_millis(50);
/// `windows.create` opens a tab. Its made-up window id is the tab's id plus
/// this, so `windows.remove` can tell it from a real window.
pub(super) const TAB_WINDOW_BASE: i64 = 1 << 40;
/// How soon to ask again for a page's tab id.
pub(super) const TAB_ID_RETRY: Duration = Duration::from_millis(100);
/// How long a call waits for its new tab before giving up on it.
pub(super) const LATER_LIMIT: Duration = Duration::from_secs(30);
/// Longer than any id the shim makes. It comes back to the extension in a
/// script, and need not be large to do so.
pub(super) const MAX_CALL_ID: usize = 128;
/// What a badge can show: Chrome stops at about this many characters too.
pub(super) const MAX_BADGE: usize = 4;

/// Margin kept between an extension popup and the display's work area edges.
pub(super) const POPUP_MARGIN: f32 = 8.;
/// Minimum usable height before a bottom-clamped popup shifts upward.
pub(super) const POPUP_MIN_USABLE_HEIGHT: f32 = 160.;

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
pub(super) const POPUP_SIZE_SCRIPT: &str = r#"if (!window.__orbitSized) {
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

pub(super) struct Extension {
    pub(super) id: String,
    pub(super) info: Info,
    /// Stays open as long as the extension is loaded.
    pub(super) host: Entity<Webview>,
    /// Set when the host page crashes so re-enable can reload it.
    pub(super) host_broken: bool,
    pub(super) _subscriptions: [Subscription; 2],
}

/// An extension turned off: it has no host page, and takes no calls.
pub(super) struct Disabled {
    /// `None` if it has stayed off since launch, so Chromium never loaded it.
    pub(super) id: Option<String>,
    pub(super) info: Info,
}

pub(in crate::browser) struct Badge {
    pub(super) text: String,
    pub(super) color: u32,
}

/// How many times Chromium is asked which extensions it loaded at launch
/// before giving up. Each try waits ten seconds for its answer.
pub(super) const LIST_ATTEMPTS: u32 = 6;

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
pub(super) enum Offer {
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

pub(super) struct OpenPopup {
    pub(super) extension: String,
    pub(super) window: WindowHandle<PopupWindow>,
    pub(super) page: Entity<Webview>,
    pub(super) owner_window_id: Option<i64>,
}

pub(super) fn popup_matches_window(current: Option<WindowId>, window_id: WindowId) -> bool {
    current == Some(window_id)
}

/// Tabs and windows as extensions see them.
#[derive(Default, Clone, PartialEq)]
pub(in crate::browser) struct Snapshot {
    pub(super) tabs: Vec<Value>,
    pub(super) windows: Vec<Value>,
    pub(super) focused: i64,
}

pub(super) type TabIds = HashMap<String, i64>;

/// What a [`Later`] is waiting to have an id.
pub(in crate::browser) enum Waiting {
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
pub(super) struct Later {
    pub(super) extension: String,
    pub(super) call: String,
    pub(super) waiting: Waiting,
    pub(super) asked: Instant,
}

/// What a call came to.
pub(in crate::browser) enum Outcome {
    Done(Value),
    /// A page was opened; see [`Later`].
    Opened(Waiting),
    /// Something else will answer: see [`Hub::reply`].
    Pending,
}

/// A call as an extension's host page passes it on.
#[derive(Debug, PartialEq, Clone)]
pub(super) struct Call {
    pub(super) id: String,
    pub(super) method: String,
    pub(super) args: Vec<Value>,
}

/// Reads a call, which is whatever the extension chose to send.
pub(super) fn parse_call(message: &str) -> Option<Call> {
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
pub(in crate::browser) struct ScopedMap<T>(HashMap<(String, Option<i64>), T>);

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

pub(in crate::browser) fn popup_window_options(
    window: &Window,
    focus: bool,
    cx: &App,
) -> WindowOptions {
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

pub(in crate::browser) fn attach_popup<T: 'static>(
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
pub(in crate::browser) fn tab_json(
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

/// An extension, as the Manage Extensions page shows it.
pub(super) fn manage_entry(info: &Info, pinned: bool) -> Value {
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

pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

pub(super) const MAX_ICON_DATA_BYTES: usize = 128 * 1024;

/// Decodes a `data:image/png;base64,...` icon URL capped at 128 KiB.
pub(super) fn decode_icon_data_url(data_url: &str) -> Option<Arc<RenderImage>> {
    let b64 = data_url.strip_prefix("data:image/png;base64,")?;
    if b64.is_empty() || b64.len() > MAX_ICON_DATA_BYTES * 4 / 3 + 4 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_ICON_DATA_BYTES {
        return None;
    }
    crate::browser::space_preview::decode_disk_preview(&bytes)
}

/// Resolves an in-extension relative icon path, rejecting `..` traversal or
/// paths escaping `ext_dir`, and decodes the image.
pub(super) fn decode_extension_icon_path(
    ext_dir: &Path,
    raw_path: &str,
) -> Option<Arc<RenderImage>> {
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
    crate::browser::space_preview::decode_disk_preview(&bytes)
}

/// A badge color: `[r, g, b, a]`, or `#rgb` / `#rrggbb` text. Color names are
/// allowed too, and left at the default.
pub(super) fn badge_color(color: &Value) -> Option<u32> {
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
pub(super) fn changes(old: &Snapshot, new: &Snapshot) -> Vec<(&'static str, Value)> {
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

/// Argument list for `action.onClicked(tab)`, omitted when no active tab exists.
pub(super) fn action_clicked_args(tab: Option<Value>) -> Option<Value> {
    tab.map(|tab| json!([tab]))
}

/// Argument list for events with an optional trailing `tab?` parameter, omitting
/// the second element when `tab` is `None` so JS listeners see `undefined` rather
/// than `null`.
pub(in crate::browser) fn optional_tab_event_args(first: Value, tab: Option<Value>) -> Value {
    match tab {
        Some(tab) => json!([first, tab]),
        None => json!([first]),
    }
}
