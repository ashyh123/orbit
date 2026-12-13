//! One browser window: the glass sidebar, the page card, and the overlays
//! that float over it (command bar, find bar, toasts).
//!
//! Tabs follow Arc's model. Pinned tabs live at the top of the sidebar and
//! survive Cmd-W, which only unloads them. Everything else is a "Today" tab,
//! newest first, and Cmd-Shift-K clears them all. Favorites are pinned tabs
//! that belong to no space: a grid of icons above the space, the same in all
//! of them.
//!
//! Spaces do too: each has its own pinned tabs and Today, a name, an icon and
//! a color that tints the window. The switcher at the bottom of the sidebar,
//! Ctrl-1 through Ctrl-9, Cmd-Opt-Left and Right, and a two-finger swipe over
//! the sidebar move between them; dropping a tab on a space's icon moves it
//! there.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::Pixels;
use gpui::{
    canvas, div, linear_color_stop, linear_gradient, point, prelude::*, px, relative, rgb, rgba,
    size, Animation, AnimationExt, AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle,
    Div, DragMoveEvent, ElementId, Entity, FocusHandle, Focusable, FontWeight, HighlightStyle,
    ImageSource, InteractiveElement, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, RenderImage, Role, ScrollWheelEvent, SharedString, Stateful, StyledText,
    Subscription, Task, TouchPhase, Window, WindowHandle,
};
use gpui_cef::{CrashKind, EditCommand, Webview, WebviewOptions, Zoom};

use crate::ui::Labelled;
use crate::{
    actions::*,
    command_bar::{CommandBar, CommandBarEvent, TabEntry},
    i18n::{t, tf},
    style::*,
    text_input::{self, TextInput},
    url::{display_host, host_range, own_page, site_start},
};

mod agent;
mod agent_island;
mod agent_pip;
mod audio;
mod downloads_ui;
mod engines;
mod extensions;
mod external;
mod folders;
mod fullscreen;
mod hint_mode;
mod hub;
mod idle;
mod import;
mod leaving;
mod links;
mod little;
mod meeting;
mod move_offer;
mod notice;
mod notifications;
mod ntp;
mod onboarding;
mod page_events;
mod page_requests;
mod page_ui;
mod pages;
pub(crate) use pages::normal_browser_window;
mod passwords;
mod pip;
pub mod profiles;
mod rename;
mod session;
mod settings_window;
mod share;
pub(crate) mod shared;
mod site_info;
mod space_dialog;
mod space_preview;
mod spaces_overview;
mod split;
mod tabdrag;
mod top_tabs;
mod unread;

pub(crate) use agent::{DeliverOptions, DeliverPresent, FinishOutcome, Go, Keep};
pub(crate) use extensions::{eval_in_core_of, profile_key};
pub(crate) use links::frontmost_window;
pub use links::{open_urls, Arrivals, WindowStart};
pub use little::restore as restore_little;
pub use notifications::start as start_notifications;
pub use onboarding::{
    is_next as onboarding_is_next, under_way as onboarding_under_way, WINDOW as ONBOARDING_WINDOW,
};
pub use page_events::on_runtime_event;
pub(crate) use pages::{browser_windows_front_first, send_downloads_to_page};
pub use session::{
    finish_session, init, launch_links_opened, note_came_back, restore_asleep, restored_place,
};

/// Every space's id and name, in sidebar order.
pub fn space_names(cx: &App) -> Vec<(u64, String)> {
    shared::SharedSpaces::names(cx)
}

/// The page a new window or tab opens on: the chosen search engine's.
pub(super) const NEW_TAB_URL: &str = "orbit://newtab";

pub(super) fn is_new_tab_url(url: &str) -> bool {
    url == NEW_TAB_URL
}

fn apply_new_tab_navigation(tab: &mut Tab, url: String, is_favorite: bool) -> bool {
    if tab.webview.is_some() || tab.resume_url.is_some() || !is_new_tab_url(&tab.url) {
        return false;
    }
    if tab.pinned || is_favorite {
        tab.resume_url = Some(url);
    } else {
        tab.url = url;
        tab.title.clear();
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToastPlacement {
    None,
    Floating,
    Sidebar,
    TopStrip,
}

pub(super) fn toast_placement(has_toast: bool, windowed: bool, top_tabs: bool) -> ToastPlacement {
    if !has_toast {
        ToastPlacement::None
    } else if !windowed {
        ToastPlacement::Floating
    } else if top_tabs {
        ToastPlacement::TopStrip
    } else {
        ToastPlacement::Sidebar
    }
}

fn home_url() -> String {
    crate::dev::var("ORBIT_DEV_HOME")
        .unwrap_or_else(|_| crate::settings::current().engine().home_url().to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum TabOrigin {
    #[default]
    User,
    Agent,
}

struct Tab {
    id: u64,
    pinned: bool,
    origin: TabOrigin,
    icon: &'static str,
    /// Where the tab points while it has no webview, and where a pinned tab
    /// or favorite goes back to when it is closed.
    url: String,
    title: String,
    /// What it has been renamed to, shown in place of the page's title.
    name: Option<String>,
    /// `None` until the tab is first opened, and again after a pinned tab is
    /// closed or a tab goes to sleep. Only loaded tabs cost a renderer process.
    webview: Option<Entity<Webview>>,
    /// The last icon the page showed. Kept after a pinned tab unloads, so its
    /// row keeps its icon.
    favicon: Option<Arc<RenderImage>>,
    /// Where a pinned tab had got to when it went to sleep. `url` stays where
    /// it was pinned.
    resume_url: Option<String>,
    /// When the tab was last showing, in seconds since the epoch.
    last_used: u64,
    /// When the tab last stopped being shown (monotonic, so lid-close sleep
    /// does not count toward short freeze/sleep timers). `None` while shown or
    /// before first load.
    inactive_since: Option<Instant>,
    /// The page's process died, and the page has not been reloaded since.
    crashed: Option<CrashKind>,
    /// The folder it is in, in its space. Only ever set on pinned tabs.
    folder: Option<u64>,
    /// The profile it loads in: its space's, or the one a favorite came with.
    /// `None` is the main one.
    profile: Option<String>,
}

impl Tab {
    /// A tab with no page yet.
    fn unloaded(id: u64, url: String, title: String, pinned: bool) -> Self {
        Self {
            id,
            pinned,
            origin: TabOrigin::User,
            icon: "world",
            url,
            title,
            name: None,
            webview: None,
            favicon: None,
            resume_url: None,
            last_used: crate::session::unix_now(),
            inactive_since: None,
            crashed: None,
            folder: None,
            profile: None,
        }
    }

    /// The tab as it is kept once closed: where its page had got to and what
    /// it was called, without the page.
    fn without_its_page(self, cx: &App) -> Self {
        let url = self.url(cx);
        let title = self.title(cx);
        // A pin keeps the address it is pinned to, and goes back to where it
        // was from there.
        let (url, resume_url) = if self.pinned {
            let moved = (url != self.url).then_some(url);
            (self.url.clone(), moved)
        } else {
            (url, None)
        };
        Self {
            url,
            title,
            resume_url,
            webview: None,
            crashed: None,
            ..self
        }
    }

    fn url(&self, cx: &App) -> String {
        self.webview
            .as_ref()
            .map(|webview| webview.read(cx).url())
            .filter(|url| !url.is_empty())
            .or_else(|| self.resume_url.clone())
            .unwrap_or_else(|| self.url.clone())
    }

    fn title(&self, cx: &App) -> String {
        if self.webview.is_none() && self.resume_url.is_none() && is_new_tab_url(&self.url) {
            return t("新标签页", "New Tab").to_string();
        }
        let live = self
            .webview
            .as_ref()
            .map(|webview| webview.read(cx).title());
        live.filter(|title| !title.is_empty())
            .or_else(|| Some(self.title.clone()).filter(|title| !title.is_empty()))
            .unwrap_or_else(|| display_host(&self.url(cx)))
    }

    /// What the sidebar calls it: its own name if it was given one, and the
    /// page's title otherwise.
    fn label(&self, cx: &App) -> String {
        self.name.clone().unwrap_or_else(|| self.title(cx))
    }
}

/// A space, as in Arc: its own pinned tabs and Today, and a name, an icon and
/// a color that tints the window while it shows.
struct Space {
    /// The same in every window and across launches.
    id: u64,
    name: String,
    /// A Tabler icon's name (always ASCII), an emoji, or empty for a plain
    /// dot.
    icon: String,
    theme: SpaceTheme,
    /// Pinned tabs first, then Today's newest first: the sidebar order, which
    /// is also what Cmd-1 through Cmd-9 count through.
    tabs: Vec<Tab>,
    /// Its favorites: pinned tabs shown as a grid of icons above the rest.
    favorites: Vec<Tab>,
    /// The tab that showed when the space was left, shown again on return.
    last_active: Option<u64>,
    /// The pinned section is folded away, all but the tab showing.
    pins_collapsed: bool,
    /// The folders its pinned tabs are in.
    folders: Vec<folders::Folder>,
    /// The profile its tabs sign in with. `None` is the main one.
    profile: Option<String>,
    /// Runtime agent control attached when an external agent is driving this
    /// space (either created for a task or claimed from the user).
    control: Option<agent::SpaceControl>,
    /// True after an agent delivers this space with `present: "notify"` until
    /// the person enters the space.
    delivered_unread: bool,
}

impl Space {
    fn new(id: u64, name: impl Into<String>, icon: impl Into<String>, theme: SpaceTheme) -> Self {
        Self {
            id,
            name: name.into(),
            icon: icon.into(),
            theme,
            tabs: Vec::new(),
            favorites: Vec::new(),
            last_active: None,
            pins_collapsed: false,
            folders: Vec::new(),
            profile: None,
            control: None,
            delivered_unread: false,
        }
    }

    fn ownership(&self) -> agent::SpaceOwnership {
        match &self.control {
            None => agent::SpaceOwnership::User,
            Some(c) if c.is_delegated_to_user() => agent::SpaceOwnership::AgentDelegatedToUser,
            Some(_) => agent::SpaceOwnership::Agent,
        }
    }

    fn is_agent_controlled(&self) -> bool {
        self.control.is_some()
    }

    fn is_task_space(&self) -> bool {
        self.control
            .as_ref()
            .is_some_and(|control| control.created_for_task)
    }

    fn has_protected_content(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.origin == TabOrigin::User || tab.pinned)
            || !self.favorites.is_empty()
            || !self.folders.is_empty()
    }

    fn should_persist(&self) -> bool {
        !self
            .control
            .as_ref()
            .is_some_and(|c| c.created_for_task && !self.has_protected_content())
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|tab| tab.pinned).count()
    }

    /// Inserts a pinned tab at the end of the pinned group, or appends an
    /// unpinned Today tab at the bottom of the list (directly above `+`).
    fn insert_tab(&mut self, tab: Tab) {
        if tab.pinned {
            let boundary = self.pinned_count();
            self.tabs.insert(boundary, tab);
        } else {
            self.tabs.push(tab);
        }
    }
}

/// The Tabler icons a space can have, offered in the space editor.
const SPACE_SYMBOLS: &[&str] = &[
    "home",
    "briefcase",
    "code-circle-2",
    "palette",
    "book",
    "school",
    "flask",
    "chart-bar",
    "pencil",
    "users",
    "device-gamepad-2",
    "music",
    "device-tv",
    "camera",
    "plane",
    "shopping-cart",
    "coffee",
    "heart",
    "plant",
    "paw",
    "ball-football",
    "rocket",
    "bulb",
    "moon",
];

/// The art a space's icon is drawn with: the filled-in one of the same
/// name, which every one of `SPACE_SYMBOLS` has. Tabler has none for a few
/// of them, and those are filled icons of the same thing under another
/// name: a person for people, headphones for music, a mug for coffee, a
/// seedling for the plant, a trophy for the ball, a flame for the rocket, an
/// area chart for the bars.
fn filled_symbol(icon: &str) -> String {
    if SPACE_SYMBOLS.contains(&icon) {
        format!("{icon}-filled")
    } else {
        icon.to_string()
    }
}

/// Whether a space's icon is one of `SPACE_SYMBOLS` rather than an emoji.
fn is_symbol(icon: &str) -> bool {
    !icon.is_empty() && icon.is_ascii() && custom_icon(icon).is_none()
}

/// What a space's icon is called when it is an SVG someone uploaded: the
/// file in [`crate::assets::SPACE_ICON_DIR`], shown in greys, or in its own
/// colors with the second prefix.
const CUSTOM_ICON: &str = "svg:";
const CUSTOM_ICON_IN_COLOR: &str = "svg-color:";

/// An uploaded icon's file, and whether it keeps its colors.
fn custom_icon(icon: &str) -> Option<(&str, bool)> {
    let (name, in_color) = match icon.strip_prefix(CUSTOM_ICON_IN_COLOR) {
        Some(name) => (name, true),
        None => (icon.strip_prefix(CUSTOM_ICON)?, false),
    };
    crate::assets::is_space_icon_name(name).then_some((name, in_color))
}

/// The biggest SVG taken as a space icon.
const MAX_SPACE_ICON: usize = 512 * 1024;

/// The emoji a space can have, offered in the space editor.
const SPACE_ICONS: &[&str] = &[
    "🏠", "💼", "🎨", "📚", "🎮", "🧪", "✈️", "🎵", "💡", "🌱", "⭐", "🔥", "🛒", "🍿", "🚀",
];

/// How many favorites fit in a row, and how tall their tiles are.
const FAVORITE_COLUMNS: usize = 4;
const FAVORITE_HEIGHT: f32 = 44.;
/// How wide a tab's right-click menu is.
const TAB_MENU_WIDTH: f32 = 188.;

/// How long switching spaces takes: the window's color blends and the new
/// space's tabs slide in.
/// How often a repeating pulse re-renders. A pulse's animation frame
/// re-renders the whole window view, so letting it follow the display at up
/// to 120 Hz burns the main thread, which is also Chromium's UI thread, for a
/// slow fade nobody can tell from this rate.
pub(super) const PULSE_FPS: f32 = 20.;
/// How often a turning or sliding loading mark re-renders; motion needs more
/// frames than a fade to look smooth.
pub(super) const MOTION_FPS: f32 = 30.;
/// How many times the badge of a Space an agent handed over pulses before it
/// holds still. It stays unread until the person opens the Space, which may
/// be hours, and a pulse for all of them would keep the window rendering.
const DELIVERED_PULSES: f32 = 3.;
const SPACE_SWITCH: Duration = Duration::from_millis(280);
/// How far the new space's tabs slide in from.
const SPACE_SLIDE_DISTANCE: f32 = 56.;
/// How far a swipe has to go to move to the next space when it is let go.
const SWIPE_THRESHOLD: f32 = 64.;
/// How far a swipe moves before it is known to be sideways or up and down.
const SWIPE_DECIDE: f32 = 8.;

/// A space switch in progress: the colors it blends from and how far off its
/// tabs start.
struct SpaceSwitch {
    start: Instant,
    from_offset: f32,
    from_space: u64,
    to_space: u64,
    target_asleep: bool,
    sync_ms: f64,
    preview_ms: f64,
    activate_ms: f64,
    signpost_id: u64,
    pacing: gpui_cef::perf::FramePacingTracker,
}

/// A two-finger swipe over the sidebar, from touch down to lift off.
#[derive(Clone, Copy)]
pub(super) enum Swipe {
    /// Not far enough yet to tell which way it goes.
    Undecided { x: f32, y: f32 },
    /// Sideways: the tabs follow the fingers by this much.
    Sideways(f32),
    /// Up and down, which is not a space switch.
    Vertical,
}

/// Logs how long it has been since the last frame of an animation, for
/// RUST_LOG=perf=debug.
fn perf_frame(what: &str) {
    static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    if !log::log_enabled!(target: "perf", log::Level::Debug) {
        return;
    }
    let now = Instant::now();
    if let Ok(mut last) = LAST.lock() {
        if let Some(gap) = last.map(|last| now - last) {
            log::debug!(target: "perf", "{what} frame after {:.1}ms", gap.as_secs_f32() * 1000.);
        }
        *last = Some(now);
    }
}

/// How far from `start` an animation of `duration` is, eased, or `None` once
/// it is over.
fn eased_since(start: Instant, duration: Duration) -> Option<f32> {
    let t = start.elapsed().as_secs_f32() / duration.as_secs_f32();
    (t < 1.).then(|| ease_out_cubic(t))
}

/// How narrow and how wide the sidebar can be dragged.
const SIDEBAR_MIN_WIDTH: f32 = 200.;
const SIDEBAR_MAX_WIDTH: f32 = 400.;
/// The sidebar never gets so wide that the page is narrower than this.
pub(in crate::browser) const PAGE_MIN_WIDTH: f32 = 400.;
/// Space between the sidebar's content and its edge.
/// How long Reload's arrow takes to turn a little way and come back when
/// pressed, and how far it turns: this much of a whole turn, to the right.
const RELOAD_NUDGE: Duration = Duration::from_millis(480);
const RELOAD_NUDGE_TURN: f32 = 0.2;

/// How far through its nudge Reload's arrow is turned, from not at all to
/// all the way and back: out quickly, over the first third, and back gently.
fn nudge(along: f32) -> f32 {
    const OUT: f32 = 0.32;
    if along < OUT {
        1. - (1. - along / OUT).powi(3)
    } else {
        let back = (along - OUT) / (1. - OUT);
        1. - back * back * (3. - 2. * back)
    }
}
/// Horizontal padding inside the sidebar container and the top toolbar.
const SIDEBAR_PAD_X: f32 = 10.;
/// GPUI-owned divider strip between the docked sidebar and the page webview so
/// native CEF views never swallow pointer hover/drag on the sidebar border.
const SIDEBAR_DIVIDER_GAP: f32 = 6.;
/// Outer margin around the inset main browser island.
const MAIN_ISLAND_INSET: f32 = 6.;
/// Corner radius of the inset main browser island.
const MAIN_ISLAND_RADIUS: f32 = 14.;
/// Horizontal padding inside the top toolbar of the main island so controls
/// stay clear of the `MAIN_ISLAND_RADIUS` corner arcs.
const MAIN_ISLAND_TOOLBAR_PAD_X: f32 = 12.;
const TOOLBAR_BUTTON_SIZE: f32 = 32.;
const TOOLBAR_BUTTON_GAP: f32 = 2.;
const TOOLBAR_RIGHT_INSET: f32 = MAIN_ISLAND_INSET + 1. + MAIN_ISLAND_TOOLBAR_PAD_X;

/// Popovers start four pixels below the toolbar, inside the main island.
fn toolbar_popup_top(top_tabs: bool) -> f32 {
    let inset = if top_tabs {
        top_tabs::top_tabs_extra_y(true)
    } else {
        MAIN_ISLAND_INSET
    };
    inset + 1. + TITLEBAR_HEIGHT + 4.
}

/// Corner radius of split panes inside the inset main island (`MAIN_ISLAND_RADIUS - PAGE_GAP`).
pub(in crate::browser) const SPLIT_PANE_RADIUS: f32 = 8.;
/// How far inside the sidebar's right padding the resize hit zone extends.
const SIDEBAR_RESIZE_INSIDE: f32 = 7.;
/// Space between split panes.
const PAGE_GAP: f32 = 6.;

/// Left offset of the right-hand main area (either the inset island or the
/// flush edge in agent/onboarding/fullscreen modes).
fn main_island_left(sidebar_width: f32, docked: f32, inset_island: bool) -> f32 {
    let collapsed_left = if inset_island { MAIN_ISLAND_INSET } else { 0. };
    collapsed_left + ((sidebar_width + SIDEBAR_DIVIDER_GAP) - collapsed_left) * docked
}

/// Desired macOS traffic light origin for the current sidebar/island state.
fn effective_traffic_lights_origin(
    inset_island: bool,
    show_sidebar: bool,
    fullscreen: bool,
) -> (f32, f32) {
    if inset_island && !show_sidebar && !fullscreen {
        (
            TRAFFIC_LIGHTS_ORIGIN.0 + MAIN_ISLAND_INSET,
            TRAFFIC_LIGHTS_ORIGIN.1 + MAIN_ISLAND_INSET,
        )
    } else {
        TRAFFIC_LIGHTS_ORIGIN
    }
}

/// Desired macOS traffic light origin including `TabBarLayout::Top`.
fn effective_traffic_lights_origin_for_layout(
    inset_island: bool,
    top_tabs: bool,
    show_sidebar: bool,
    fullscreen: bool,
) -> (f32, f32) {
    if inset_island && top_tabs && !fullscreen {
        top_tabs::TOP_TRAFFIC_LIGHTS_ORIGIN
    } else {
        effective_traffic_lights_origin(inset_island, show_sidebar, fullscreen)
    }
}

/// Returns `(corner_radius, bottom_corners_only)` for the active webview.
fn webview_corner_spec(inset_island: bool, is_agent: bool, is_split: bool) -> (f32, bool) {
    if is_agent {
        (PAGE_RADIUS, false)
    } else if inset_island && is_split {
        (SPLIT_PANE_RADIUS, false)
    } else if inset_island {
        (MAIN_ISLAND_RADIUS - 1., true)
    } else {
        (0., false)
    }
}

/// Horizontal hit span `(left, width)` for the sidebar resize handle.
///
/// Docked, the handle straddles `sidebar_width` (`[W - SIDEBAR_RESIZE_INSIDE,
/// W + SIDEBAR_DIVIDER_GAP]`) inside GPUI-owned space. Floating, `page_left`
/// is `0`, so the handle stays strictly inside `card` (`[card_right -
/// SIDEBAR_RESIZE_INSIDE, card_right]`) to avoid windowed CEF occlusion.
fn sidebar_resize_hit_span(card_left: f32, sidebar_width: f32, floating: bool) -> (f32, f32) {
    let right = card_left + sidebar_width;
    let extra_right = if floating { 0. } else { SIDEBAR_DIVIDER_GAP };
    (
        right - SIDEBAR_RESIZE_INSIDE,
        SIDEBAR_RESIZE_INSIDE + extra_right,
    )
}

/// Computes the sidebar rectangle `(left, top, width, height)` in window
/// coordinates for the current slide progress.
///
/// Both docked and temporary peeking sidebars sit flush against the window's
/// left, top, and bottom edges (`left = 0` when fully shown, `top = 0`,
/// `height = viewport_height`); the only difference when peeking is that the
/// sidebar overlays the page without pushing `page_left`.
fn sidebar_card_rect(viewport_height: f32, sidebar_width: f32, shown: f32) -> (f32, f32, f32, f32) {
    let left = -sidebar_width * (1. - shown);
    (left, 0., sidebar_width, viewport_height.max(0.))
}

/// Horizontal origin (`x`) of the unified sidebar toggle button in window
/// coordinates, shared by the top toolbar (collapsed) and the sidebar titlebar
/// (peeking or docked) so the button never duplicates or shifts across states.
fn sidebar_toggle_left(fullscreen: bool) -> f32 {
    if fullscreen {
        SIDEBAR_PAD_X
    } else {
        TRAFFIC_LIGHTS_WIDTH
    }
}

/// Unified visibility of browser-level window chrome derived from window and
/// fullscreen state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChromeVisibility {
    show_toolbar: bool,
    allow_sidebar: bool,
    hide_traffic_lights: bool,
}

/// Computes toolbar, sidebar/hover-peek, and native macOS traffic-light
/// visibility from one place so transitional or non-native page fullscreen
/// never leaves traffic lights floating over borderless page content.
///
/// In native fullscreen, AppKit moves the three standard buttons into its
/// auto-hiding fullscreen titlebar, so `hide_traffic_lights` stays `false`
/// there to avoid leaving the revealed fullscreen titlebar empty.
fn chrome_visibility(
    onboarding: bool,
    is_agent: bool,
    page_fullscreen: bool,
    native_fullscreen: bool,
) -> ChromeVisibility {
    let normal_chrome = !onboarding && !is_agent && !page_fullscreen;
    ChromeVisibility {
        show_toolbar: normal_chrome,
        allow_sidebar: normal_chrome,
        hide_traffic_lights: (onboarding || page_fullscreen) && !native_fullscreen,
    }
}

/// The address pill's hover group: what shows only while the pointer is on
/// the pill belongs to it.
pub(in crate::browser) const ADDRESS_GROUP: &str = "address";

/// How close to the window's left edge the pointer has to be to peek.
const PEEK_EDGE: f32 = 16.;
/// How long the pointer rests on the edge before the sidebar peeks out.
const PEEK_OPEN_DELAY: Duration = Duration::from_millis(90);
/// How long after the pointer leaves a peeking sidebar it goes away.
const PEEK_CLOSE_DELAY: Duration = Duration::from_millis(150);

/// Corner radius shared by floating dialogs and prompts.
pub(in crate::browser) const FLOATING_SIDEBAR_RADIUS: f32 = 12.;
/// How long the peeking sidebar takes to float in.
pub(crate) const PEEK_SLIDE_IN: Duration = Duration::from_millis(210);
/// How long it takes to go away again: sooner, as nobody is waiting for it.
const PEEK_SLIDE_OUT: Duration = Duration::from_millis(140);
/// How much of the page shows through the peeking sidebar: none, as text
/// under the tabs made both hard to read.
const FLOATING_SIDEBAR_PAGE_OPACITY: f32 = 0.;

/// The page's margin from the window's edges while the sidebar is out.
const PAGE_MARGIN: f32 = 10.;
/// How round the page's corners are while the sidebar is out.
const PAGE_RADIUS: f32 = 12.;

/// How long the sidebar takes to slide in or out.
const SIDEBAR_SLIDE: Duration = Duration::from_millis(260);

/// A sidebar slide in progress. `from` is where it started, so toggling again
/// mid-slide reverses smoothly from wherever it is.
struct SidebarSlide {
    start: Instant,
    from: f32,
}

/// The peeking sidebar floating in: it sets off gently, where an ease-out
/// would jump a tenth of the way in its first frame, and lands softly.
pub(crate) fn ease_peek_in(t: f32) -> f32 {
    cubic_bezier(0.25, 0.1, 0., 1., t)
}

/// And floating out: it gathers speed on its way off the window.
fn ease_peek_out(t: f32) -> f32 {
    cubic_bezier(0.4, 0., 1., 1., t)
}

/// CSS's `cubic-bezier(x1, y1, x2, y2)` at `t`, both from 0 to 1.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    // The curve at `s`, for control points 0, `a`, `b` and 1.
    let at = |a: f32, b: f32, s: f32| {
        let r = 1. - s;
        3. * r * r * s * a + 3. * r * s * s * b + s * s * s
    };
    // Which `s` puts the curve at `t` across: halving finds it to well under
    // a pixel of slide.
    let (mut low, mut high) = (0., 1.);
    for _ in 0..20 {
        let middle = (low + high) / 2.;
        if at(x1, x2, middle) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    at(y1, y2, (low + high) / 2.)
}

/// Fast out of the gate, gentle at the end.
fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

/// Where the sidebar is being drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarLayout {
    /// Beside the page, under the traffic lights.
    Window,
    /// Beside the page in fullscreen, which has no traffic lights.
    Fullscreen,
}

/// One entry in a window's recently-closed list, linked to `ClosedTab` by `close_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ClosedEntry {
    close_id: u64,
    url: String,
    title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UndoBatchKind {
    CloseTab,
    ClearUnpinned,
}

struct UndoBatch {
    kind: UndoBatchKind,
    tabs: Vec<ClosedTab>,
}

/// A tab that was taken out of the sidebar, and where it was, so that Cmd-Z
/// can put it back there.
struct ClosedTab {
    close_id: u64,
    /// The tab without its page. Its id is not used again.
    tab: Tab,
    /// The id of the space it was in.
    space: u64,
    /// Among the space's favorites, not its tabs.
    favorite: bool,
    /// Where it was in that list.
    index: usize,
}

/// How many closes Cmd-Z goes back through.
const UNDO_CLOSED_KEPT: usize = 30;
/// How many closed tabs each window keeps in memory for Cmd-Shift-T
/// (matches `crate::session::CLOSED_KEPT`).
const CLOSED_KEPT: usize = 100;
/// Maximum number of cleared sidebar Recent URLs kept in memory.
const RECENT_CLEARED_URLS_CAP: usize = 256;

/// Evicts an image from every window's sprite atlas once the current effect
/// cycle returns any updating `BrowserWindow` to `App`.
pub(super) fn drop_image_deferred(image: Arc<RenderImage>, cx: &mut App) {
    cx.defer(move |cx| cx.drop_image(image, None));
}

/// Drops the oldest closed-tab entries when `closed` exceeds `cap`.
fn cap_closed(closed: &mut Vec<ClosedEntry>, cap: usize) {
    let over = closed.len().saturating_sub(cap);
    if over > 0 {
        closed.drain(..over);
    }
}

fn take_closed_tab_by_id(undo_closed: &mut Vec<UndoBatch>, close_id: u64) -> Option<ClosedTab> {
    let mut removed = None;
    for batch in &mut *undo_closed {
        if let Some(pos) = batch.tabs.iter().position(|tab| tab.close_id == close_id) {
            removed = Some(batch.tabs.remove(pos));
            break;
        }
    }
    if removed.is_some() {
        undo_closed.retain(|batch| !batch.tabs.is_empty());
    }
    removed
}

fn remove_closed_ids(closed: &mut Vec<ClosedEntry>, close_ids: &[u64]) {
    closed.retain(|entry| !close_ids.contains(&entry.close_id));
}

fn should_focus_restored_batch(kind: UndoBatchKind, len: usize) -> bool {
    kind == UndoBatchKind::CloseTab && len == 1
}

fn clear_sidebar_transient_for_layout<T, D>(
    layout: crate::settings::TabBarLayout,
    peeking: &mut bool,
    peek_task: &mut Option<T>,
    sidebar_drag: &mut Option<D>,
) -> bool {
    if layout != crate::settings::TabBarLayout::Top {
        return false;
    }
    let changed = *peeking || peek_task.is_some() || sidebar_drag.is_some();
    *peeking = false;
    *peek_task = None;
    *sidebar_drag = None;
    changed
}

/// FIFO-bounded URL set with O(1) membership lookups.
#[derive(Default)]
struct BoundedUrlSet {
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl BoundedUrlSet {
    fn insert(&mut self, url: String, cap: usize) {
        if cap == 0 || !self.set.insert(url.clone()) {
            return;
        }
        self.order.push_back(url);
        while self.order.len() > cap {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    fn remove(&mut self, url: &str) {
        if self.set.remove(url) {
            if let Some(pos) = self.order.iter().position(|entry| entry == url) {
                self.order.remove(pos);
            }
        }
    }

    fn contains(&self, url: &str) -> bool {
        self.set.contains(url)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.set.len()
    }
}

/// Closes a panel window laid over the browser window (the command bar).
fn close_overlay(overlay: gpui::AnyWindowHandle, cx: &mut App) {
    if overlay
        .update(cx, |_, window, _| window.remove_window())
        .is_err()
    {
        cx.defer(move |cx| {
            overlay
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        });
    }
}

/// A tab being dragged in the sidebar, and the preview that follows the
/// pointer.
#[derive(Clone)]
struct DraggedTab {
    id: u64,
    title: SharedString,
    icon: &'static str,
    favicon: Option<Arc<RenderImage>>,
    /// The color of the space it comes from, which it wears.
    ground: u32,
    /// Set while the row it is held over offers to split with it: then it
    /// fades, so the row's offer can be read through it.
    joining: std::rc::Rc<std::cell::Cell<bool>>,
}

/// The size of the preview that follows the pointer.
const DRAGGED_TAB_SIZE: (f32, f32) = (220., 34.);
const DRAGGED_TAB_RADIUS: f32 = 10.;

impl Render for DraggedTab {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // A piece of its space, as the sidebar it came out of is.
        div()
            .bg(rgba(self.ground << 8 | 0xff))
            .border_1()
            .border_color(rgba(colors().stroke))
            .shadow(vec![edge_highlight()])
            .when(self.joining.get(), |tab| tab.opacity(0.45))
            .flex()
            .items_center()
            .gap_2()
            .w(px(DRAGGED_TAB_SIZE.0))
            .h(px(DRAGGED_TAB_SIZE.1))
            .px_2()
            .rounded(px(DRAGGED_TAB_RADIUS))
            .text_sm()
            .text_color(rgba(colors().text))
            .child(match &self.favicon {
                Some(favicon) => gpui::img(ImageSource::Render(favicon.clone()))
                    .size(px(16.))
                    .rounded(px(3.))
                    .into_any_element(),
                None => icon(self.icon, rgba(colors().text)).into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.title.clone()),
            )
    }
}

/// Where a dragged tab goes when the pointer is over something in the
/// sidebar. Tabs reorder live while dragging, the way Arc's do.
#[derive(Clone, Copy)]
enum DropSlot {
    /// Take this tab's place, and its section.
    Tab(u64),
    /// Take this favorite's place.
    Favorite(u64),
    /// The end of the favorites.
    FavoritesEnd,
    /// The end of this folder, pinning the tab if it was not.
    Folder(u64),
    /// The top of the pinned tabs.
    PinnedStart,
    /// The bottom of the pinned tabs, outside every folder.
    PinnedEnd,
    /// The top of Today.
    TodayStart,
    /// The bottom of Today.
    TodayEnd,
}
/// A row in a right-click menu. `danger` turns it red under the pointer; gpui
/// allows one hover style per element, so it is part of the one set here.
fn menu_item(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    danger: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::MenuItem)
        .aria_label(label)
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(30.))
        .pl_2()
        .pr_3()
        .rounded(px(8.))
        .text_sm()
        .cursor_pointer()
        .hover(move |style| {
            let style = style.bg(rgba(colors().glass_hover));
            if danger {
                style.text_color(rgba(colors().danger))
            } else {
                style
            }
        })
        .child(icon(icon_name, rgba(colors().text_dim)))
        .child(div().min_w_0().truncate().child(label))
}

/// The find bar: its field, and what the page was last searched for.
struct FindBar {
    input: Entity<TextInput>,
    searched: String,
}

/// Whether the find field's text, now `committed`, is a new search. Not
/// while an input method is composing (`None`): pinyin is no query. Nor
/// for the same text again, which would step to the next match.
fn needs_search(committed: Option<&str>, searched: &str) -> bool {
    committed.is_some_and(|query| query != searched)
}

/// What Enter and Esc do in one of the browser's own fields. The rest of
/// the keys are the field's, IME included.
enum FieldKey {
    Submit { reverse: bool },
    Cancel,
}

impl FieldKey {
    fn of(keystroke: &Keystroke) -> Option<Self> {
        match keystroke.key.as_str() {
            "enter" => Some(Self::Submit {
                reverse: keystroke.modifiers.shift,
            }),
            "escape" => Some(Self::Cancel),
            _ => None,
        }
    }
}

/// One of the browser's own one-line fields: find, the sidebar filter, a
/// name being edited. It takes keys under `focus`, which the window watches,
/// and starts with `text`, all selected if `select_all` so typing replaces
/// it.
fn browser_field(
    placeholder: &'static str,
    text: String,
    select_all: bool,
    focus: &FocusHandle,
    cx: &mut App,
) -> Entity<TextInput> {
    let focus = focus.clone();
    cx.new(|cx| {
        let mut input = TextInput::new(placeholder, cx).with_focus_handle(focus);
        input.set_text(text, select_all, cx);
        input
    })
}

#[cfg(test)]
mod field_tests {
    use super::*;

    #[test]
    fn pinyin_being_composed_does_not_search_the_page() {
        // "ni" sits in the candidate window: nothing to look for yet.
        assert!(!needs_search(None, ""));
        assert!(!needs_search(None, "a"));
        // Chosen, it is the query.
        assert!(needs_search(Some("你"), ""));
    }

    #[test]
    fn the_same_text_again_does_not_step_to_the_next_match() {
        // A composition cancelled with Esc leaves the text as it was.
        assert!(!needs_search(Some("你好"), "你好"));
        // Deleted down to nothing, the search is cleared.
        assert!(needs_search(Some(""), "a"));
    }

    #[test]
    fn enter_and_esc_belong_to_the_bar_and_the_rest_to_the_field() {
        let key = |source| FieldKey::of(&Keystroke::parse(source).unwrap());
        assert!(matches!(
            key("enter"),
            Some(FieldKey::Submit { reverse: false })
        ));
        assert!(matches!(
            key("shift-enter"),
            Some(FieldKey::Submit { reverse: true })
        ));
        assert!(matches!(key("escape"), Some(FieldKey::Cancel)));
        assert!(key("backspace").is_none());
        assert!(key("a").is_none());
    }
}

pub struct BrowserWindow {
    /// Opened ahead of the engine, with nothing in it yet: see
    /// [`Self::waiting`]. Until [`Self::open`] has run it has no spaces and
    /// draws nothing.
    opening: bool,
    /// A first run: the welcome page is the whole window, a small one with
    /// no sidebar, no traffic lights and no commands, until its last step is
    /// done. See `onboarding.rs`.
    onboarding: bool,
    /// Never empty, once the window is open.
    spaces: Vec<Space>,
    /// The space showing, as an index into `spaces`.
    current: usize,
    /// The tab showing. Always in the current space.
    active: Option<u64>,
    /// Tab ids, most recently used first. Ctrl-Tab flips between the first two.
    recent: Vec<u64>,
    /// Closed tabs, most recent last, for Cmd-Shift-T.
    closed: Vec<ClosedEntry>,
    /// What Cmd-Z puts back, the last thing closed last. Each is what one
    /// act took out of the sidebar: a tab, or all the tabs a Clear did.
    undo_closed: Vec<UndoBatch>,
    next_id: u64,
    next_close_id: u64,

    /// The command bar's window, while it is open.
    command_bar: Option<(WindowHandle<CommandBar>, Subscription)>,
    /// A command bar that has been used and is on its way out: the browser
    /// has moved on, and its window closes when it says it is gone.
    leaving_command_bar: Option<(WindowHandle<CommandBar>, Subscription)>,
    /// The address field is not drawn: the command bar has come out of it
    /// and lies over it, and the field's edge would show around the bar's.
    address_hidden: bool,
    find: Option<FindBar>,
    find_focus: FocusHandle,
    root_focus: FocusHandle,
    /// The tab whose right-click menu is open, and where it was clicked.
    tab_menu: Option<(u64, gpui::Point<Pixels>)>,
    tab_menu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The tab row under the pointer.
    hovered_tab: Option<u64>,
    space_switch: Option<SpaceSwitch>,
    swipe: Option<Swipe>,
    /// A swipe that was let go short of switching, springing back.
    swipe_release: Option<SidebarSlide>,

    show_sidebar: bool,
    /// The sidebar is hidden but floating over the page for now, because the
    /// pointer went to the window's left edge.
    peeking: bool,
    /// A pending peek in or out (see `peek_on_mouse_move`).
    peek_task: Option<Task<()>>,
    /// The width the sidebar was dragged to, and is saved at.
    sidebar_width: f32,
    /// The width it is drawn at: the dragged width, narrowed when the window
    /// is too small to also give the page `PAGE_MIN_WIDTH`. Set each render.
    visible_sidebar_width: f32,
    traffic_lights_hidden: bool,
    /// Last applied macOS traffic light origin `(x, y)`.
    traffic_lights_origin: (f32, f32),
    /// How far the traffic lights are drawn off their place, riding with
    /// the sidebar, and how solid.
    traffic_lights_at: (f32, f32),
    /// While the sidebar's edge is being dragged: how far right of the
    /// sidebar's width the pointer grabbed it, so the edge stays under it.
    sidebar_drag: Option<f32>,
    /// Current width of the right-side extension panel, persisted in prefs.
    pub(in crate::browser) extension_panel_width: f32,
    /// While the extension panel's left edge is being dragged: `(start_x, start_width)`.
    pub(in crate::browser) extension_panel_drag: Option<(f32, f32)>,
    /// Whether the right-side extension panel is temporarily collapsed to a slim rail.
    pub(in crate::browser) extension_panel_collapsed: bool,
    /// The tab being dragged in the sidebar, shown faded in its new place.
    dragging_tab: Option<u64>,
    /// How far the sidebar is out, moving: kept open or peeking.
    sidebar_slide: Option<SidebarSlide>,
    /// How much room the page makes for the sidebar, moving: only when it is
    /// kept open. A peeking sidebar floats over the page instead.
    dock_slide: Option<SidebarSlide>,
    /// A windowed page held at its widest while the sidebar slides, so it
    /// moves instead of relaying out every frame.
    held_page: Option<Entity<Webview>>,
    toast: Option<SharedString>,
    /// Bumped per toast, so an old toast's timer cannot hide a newer one.
    toast_generation: u64,
    /// Calls in progress, and the one shown in the sidebar.
    calls: meeting::Calls,
    /// Cached GPUI window ID for non-reentrant window lookups (e.g. idle checks).
    window_id: Option<gpui::WindowId>,
    /// Floating Agent PiP monitor window, and the space id it tracks.
    agent_pip: Option<(u64, WindowHandle<agent_pip::AgentPipWindow>)>,
    /// Top-center Liquid Glass Dynamic Island control pill window.
    agent_island: Option<WindowHandle<agent_island::AgentIslandWindow>>,
    agent_island_opening: bool,
    parent_window_ref: Option<crate::window_chrome::ParentWindowRef>,
    /// Who page scripts have said hello from.
    /// Sites waiting on the strip about notifications.
    asking: notifications::Asking,
    /// What is being shared, and the picker for it.
    sharing: share::Sharing,
    /// Store pages whose install button is ours.
    store_pages: extensions::StorePages,
    /// What pages show in the chrome: strips, sound, the site info popover.
    page_ui: page_ui::PageUi,
    /// The dialog a space is made or changed in, while it is open.
    space_dialog: Option<space_dialog::OpenDialog>,
    /// When Reload was last pressed, and which press that was: its arrow
    /// is nudged round and back from then.
    reload_pressed: Option<(Instant, u64)>,
    /// Keeping this window in the session file.
    session: session::WindowSession,
    /// Pages asked whether they can be unloaded.
    idle: idle::IdleTabs,
    /// What went wrong last time, until it is dismissed.
    crash_notice: Option<crate::restore::Notice>,
    /// Whether to ask about usage counts, for someone who installed before
    /// the question was in onboarding, or left it unanswered there.
    usage_question: bool,
    /// The offer to move the app to Applications, where it can update.
    move_offer: Option<move_offer::MoveOffer>,
    /// Where the cards over the page were laid out.
    notices: notice::Notices,
    /// Pages that want to go somewhere, or take up more room.
    links: links::Links,
    /// The article reader mode is waiting for.
    reader: Option<pages::ReaderRequest>,
    /// The folder whose right-click menu is open, and where it was clicked.
    folder_menu: Option<(u64, gpui::Point<Pixels>)>,
    /// The folder being renamed, and its name so far.
    folder_edit: Option<(u64, Entity<TextInput>)>,
    folder_edit_focus: FocusHandle,
    /// The tab being renamed, and its name so far.
    tab_edit: Option<(u64, Entity<TextInput>)>,
    tab_edit_focus: FocusHandle,
    /// Tabs whose video Orbit floated when they were left, to put back when
    /// they show again.
    floated: HashSet<u64>,
    /// The tab waiting for its profile to load, to be shown once it has.
    waiting_for_profile: Option<u64>,
    /// A showing tab that lost its page to a change of profile, to load again.
    reload_in_profile: Option<u64>,
    /// Whether extensions reached each profile: `None` while finding out.
    profile_extensions: HashMap<String, Option<bool>>,
    /// Full-window Spaces Overview Gallery is open.
    spaces_overview: bool,
    /// The inline sidebar filter's field, while it is open.
    sidebar_filter_input: Option<Entity<TextInput>>,
    /// What the sidebar is filtered by: the field's committed text, so
    /// pinyin still being composed filters nothing.
    sidebar_filter: String,
    sidebar_filter_focus: FocusHandle,
    /// Cached real-page thumbnails per Space ID, only populated while Spaces Overview is open.
    space_previews: HashMap<u64, Arc<RenderImage>>,
    /// Compressed JPEG previews for ephemeral (private / non-persisted Agent) Spaces.
    ephemeral_space_preview_jpegs: HashMap<u64, Vec<u8>>,
    /// Last captured (url, timestamp) per Space ID to rate-limit background captures.
    preview_captured_at: HashMap<u64, (String, Instant)>,
    /// True while awaiting the brief pre-hide capture before opening Spaces Overview.
    overview_opening: bool,
    /// Whether the bottom-anchored Recent footer in the sidebar is expanded.
    recent_open: bool,
    /// URLs cleared from the sidebar Recent footer (without erasing Cmd+Shift+T
    /// or full browser history).
    recent_cleared_urls: BoundedUrlSet,
    /// Laid-out window bounds of the top toolbar address pill, updated each
    /// render so `Cmd-L` / clicking the address bar anchors in place over it.
    address_bar_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Last non-agent user space viewed in this window, so closing or toggling
    /// out of an ephemeral Agent Space returns smoothly to it.
    last_user_space: Option<u64>,
    /// Per-Space adblock overrides (`None`/absent falls back to `Settings.adblock`).
    space_adblock: HashMap<u64, bool>,
    /// WebMCP tools discovered per tab ID, surfaced as an "Agent-Ready" badge.
    webmcp_tools: HashMap<u64, Vec<String>>,
    /// Chrome-style New Tab Page state (prefs, realbox input, shortcut modal, drawer).
    ntp: ntp::NtpState,
}

impl BrowserWindow {
    /// A window, with what `start` says it opens with.
    pub fn new(start: WindowStart, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::bare(cx);
        this.open(start, window, cx);
        this
    }

    /// A window that is on the screen before there is an engine to show a
    /// page with: the window and nothing in it. [`Self::open`] is the rest,
    /// once the engine has started. A start opens its windows this way, so
    /// that macOS is putting them up while the engine starts.
    pub fn waiting(cx: &mut Context<Self>) -> Self {
        let mut this = Self::bare(cx);
        this.opening = true;
        this
    }

    /// Whether this is still a window with nothing in it.
    pub fn is_opening(&self) -> bool {
        self.opening
    }

    /// The window's own state, before it has anything to show.
    fn bare(cx: &mut Context<Self>) -> Self {
        Self {
            opening: false,
            onboarding: false,
            spaces: Vec::new(),
            current: 0,
            tab_menu: None,
            tab_menu_bounds: Rc::new(Cell::new(None)),
            hovered_tab: None,
            active: None,
            recent: Vec::new(),
            closed: Vec::new(),
            undo_closed: Vec::new(),
            next_id: 0,
            next_close_id: 0,
            command_bar: None,
            leaving_command_bar: None,
            address_hidden: false,
            find: None,
            find_focus: cx.focus_handle(),
            root_focus: cx.focus_handle(),
            space_switch: None,
            swipe: None,
            swipe_release: None,
            show_sidebar: true,
            peeking: false,
            peek_task: None,
            sidebar_width: crate::prefs::sidebar_width()
                .unwrap_or(SIDEBAR_WIDTH)
                .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH),
            visible_sidebar_width: SIDEBAR_WIDTH,
            sidebar_drag: None,
            extension_panel_width: crate::prefs::extension_panel_width()
                .unwrap_or(extensions::PANEL_DEFAULT_WIDTH)
                .clamp(extensions::PANEL_MIN_WIDTH, extensions::PANEL_MAX_WIDTH),
            extension_panel_drag: None,
            extension_panel_collapsed: false,
            dragging_tab: None,
            traffic_lights_hidden: false,
            traffic_lights_origin: TRAFFIC_LIGHTS_ORIGIN,
            traffic_lights_at: (0., 1.),
            sidebar_slide: None,
            dock_slide: None,
            held_page: None,
            toast: None,
            toast_generation: 0,
            calls: Default::default(),
            window_id: None,
            agent_pip: None,
            agent_island: None,
            agent_island_opening: false,
            parent_window_ref: None,
            asking: Default::default(),
            sharing: Default::default(),
            store_pages: Default::default(),
            page_ui: Default::default(),
            reload_pressed: None,
            space_dialog: None,
            session: Default::default(),
            idle: Default::default(),
            crash_notice: None,
            usage_question: false,
            move_offer: None,
            notices: notice::Notices::default(),
            links: Default::default(),
            reader: None,
            folder_menu: None,
            folder_edit: None,
            folder_edit_focus: cx.focus_handle(),
            tab_edit: None,
            tab_edit_focus: cx.focus_handle(),
            floated: HashSet::new(),
            waiting_for_profile: None,
            reload_in_profile: None,
            profile_extensions: HashMap::new(),
            spaces_overview: false,
            sidebar_filter_input: None,
            sidebar_filter: String::new(),
            sidebar_filter_focus: cx.focus_handle(),
            space_previews: HashMap::new(),
            ephemeral_space_preview_jpegs: HashMap::new(),
            preview_captured_at: HashMap::new(),
            overview_opening: false,
            recent_open: false,
            recent_cleared_urls: BoundedUrlSet::default(),
            address_bar_bounds: Rc::new(Cell::new(Bounds::default())),
            last_user_space: None,
            space_adblock: HashMap::new(),
            webmcp_tools: HashMap::new(),
            ntp: ntp::NtpState::new(cx),
        }
    }

    /// Fills the window in: its spaces, what `start` opens it with, and
    /// everything that watches it from then on. Once, for a window made by
    /// [`Self::waiting`]; [`Self::new`] does it itself.
    pub fn open(&mut self, start: WindowStart, window: &mut Window, cx: &mut Context<Self>) {
        let this = self;
        this.opening = false;
        this.window_id = Some(window.window_handle().window_id());
        // Light or dark, as the system is, and again whenever it changes.
        crate::style::set_appearance(window.appearance());
        cx.observe_window_appearance(window, |_, window, cx| {
            if crate::style::set_appearance(window.appearance()) {
                cx.refresh_windows();
            }
            cx.notify();
        })
        .detach();
        cx.observe_window_bounds(window, |this, window, cx| {
            this.sync_agent_island(window, cx);
        })
        .detach();
        // Spaces and their pins, not loaded until opened, then whatever the
        // window was opened for.
        this.load_spaces(cx);
        this.begin(start, window, cx);
        this.watch_tab_rename(window, cx);
        // The History menu lists what the window in front closed. Looked at
        // after this update, when the window can be read again.
        cx.observe_self(|_, cx| cx.defer(pages::sync_history_menu))
            .detach();
        cx.observe_window_activation(window, |_, _, cx| cx.defer(pages::sync_history_menu))
            .detach();
        // An agent's window keeps to its own space and is not kept for the
        // next launch. It goes without extensions for now.
        if !this.is_private() && !this.is_agent() {
            this.watch_session(window, cx);
            Self::watch_shared_spaces(window, cx);
            Self::attach_extensions(window, cx);
        }
        Self::watch_idle_tabs(cx);
        Self::watch_downloads(window, cx);
        Self::dev_call(window, cx);
        cx.notify();
    }

    // The sidebar

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        if self.has_no_sidebar() {
            return;
        }
        // Toggling while peeking keeps the sidebar out for good.
        // The page then makes room for it, from under the floating sidebar.
        let (from, _) = self.sidebar_progress();
        let (dock_from, _) = self.dock_progress();
        self.peeking = false;
        self.peek_task = None;
        self.show_sidebar = !self.show_sidebar;
        self.dock_slide = Some(SidebarSlide {
            start: Instant::now(),
            from: dock_from,
        });
        self.start_sidebar_slide(from, cx);
    }

    /// Whether the sidebar is out: kept open, or peeking.
    fn sidebar_visible(&self) -> bool {
        self.show_sidebar || self.peeking
    }

    /// A window that has no sidebar at all, shown or to bring out: a first
    /// run, and an agent's window.
    fn has_no_sidebar(&self) -> bool {
        self.onboarding || self.is_agent()
    }

    /// Unified chrome visibility for this window.
    fn chrome_visibility(&self, native_fullscreen: bool) -> ChromeVisibility {
        chrome_visibility(
            self.onboarding,
            self.is_agent(),
            self.is_page_fullscreen(),
            native_fullscreen,
        )
    }

    /// Floats the hidden sidebar out over the page, or puts it back, with
    /// the same slide as Cmd-S. The page stays where it is.
    fn set_peeking(&mut self, peeking: bool, cx: &mut Context<Self>) {
        log::debug!(target: "input", "peek {peeking}: was {}, kept {}", self.peeking, self.show_sidebar);
        if self.peeking != peeking && !self.show_sidebar {
            let (from, _) = self.sidebar_progress();
            self.peeking = peeking;
            self.start_sidebar_slide(from, cx);
        }
    }

    /// Slides from `from`, where the sidebar was before its state changed,
    /// to wherever the new state puts it.
    fn start_sidebar_slide(&mut self, from: f32, cx: &mut Context<Self>) {
        self.sidebar_slide = Some(SidebarSlide {
            start: Instant::now(),
            from,
        });
        cx.notify();
    }

    /// With the sidebar hidden, resting the pointer on the window's left
    /// edge brings it out, and moving away puts it back, as in Arc. Both wait
    /// a moment, so brushing past the edge does nothing and the sidebar does
    /// not flicker.
    fn peek_on_mouse_move(&mut self, x: f32, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_top_tabs() || !self.chrome_visibility(window.is_fullscreen()).allow_sidebar {
            return;
        }
        if self.show_sidebar || self.sidebar_drag.is_some() || self.dragging_tab.is_some() {
            return;
        }
        let peeking = self.peeking;
        let wanted = if peeking {
            // Keep it out while the pointer is over it, or close to it.
            x <= self.visible_sidebar_width + 24.
        } else {
            x <= PEEK_EDGE
        };
        if wanted == peeking {
            // Already where the pointer wants it: drop any pending change.
            self.peek_task = None;
            return;
        }
        if self.peek_task.is_some() {
            return;
        }
        let delay = if wanted {
            PEEK_OPEN_DELAY
        } else {
            PEEK_CLOSE_DELAY
        };
        self.peek_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                this.peek_task = None;
                this.set_peeking(wanted, cx);
            })
            .ok();
        }));
    }

    /// Cmd-M. The command bar is a window of its own, which macOS would leave
    /// on screen, so it closes first.
    fn minimize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_overlays = self.command_bar.is_some() || self.leaving_command_bar.is_some();
        self.close_command_bar(cx);
        if !had_overlays {
            window.minimize_window();
            return;
        }
        cx.spawn_in(window, async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            cx.update(|window, _| window.minimize_window()).ok();
        })
        .detach();
    }

    /// How far the sidebar is out, from 0 (hidden) to 1 (shown), and whether
    /// it is still moving.
    fn sidebar_progress(&self) -> (f32, bool) {
        if !self.chrome_visibility(false).allow_sidebar {
            return (0., false);
        }
        // Peeking in or out, with the page staying put: no Cmd-S slide of
        // the page is under way.
        let floating = !self.show_sidebar && self.dock_slide.is_none();
        let (duration, ease): (Duration, fn(f32) -> f32) = if !floating {
            (SIDEBAR_SLIDE, ease_out_cubic)
        } else if self.peeking {
            (PEEK_SLIDE_IN, ease_peek_in)
        } else {
            (PEEK_SLIDE_OUT, ease_peek_out)
        };
        Self::slide_progress(
            self.sidebar_slide.as_ref(),
            self.sidebar_visible(),
            duration,
            ease,
        )
    }

    /// How much room the page makes for the sidebar, from 0 (none: it fills
    /// the window, and a peeking sidebar floats over it) to 1 (kept open
    /// beside it), and whether that is still changing.
    fn dock_progress(&self) -> (f32, bool) {
        if !self.chrome_visibility(false).allow_sidebar {
            return (0., false);
        }
        Self::slide_progress(
            self.dock_slide.as_ref(),
            self.show_sidebar,
            SIDEBAR_SLIDE,
            ease_out_cubic,
        )
    }

    fn slide_progress(
        slide: Option<&SidebarSlide>,
        shown: bool,
        duration: Duration,
        ease: fn(f32) -> f32,
    ) -> (f32, bool) {
        let target = if shown { 1. } else { 0. };
        let Some(slide) = slide else {
            return (target, false);
        };
        let elapsed = slide.start.elapsed().as_secs_f32() / duration.as_secs_f32();
        if elapsed >= 1. {
            return (target, false);
        }
        let eased = ease(elapsed);
        (slide.from + (target - slide.from) * eased, true)
    }

    // Tabs

    /// Adds an unloaded tab in its sidebar position and returns its id.
    fn add_tab(&mut self, url: String, title: String, icon: &'static str, pinned: bool) -> u64 {
        self.add_tab_in(self.current, url, title, icon, pinned)
    }

    /// The same, in any space: `space` is an index into `spaces`.
    fn add_tab_in(
        &mut self,
        space: usize,
        url: String,
        title: String,
        icon: &'static str,
        pinned: bool,
    ) -> u64 {
        let id = self.next_tab_id();
        let space = &mut self.spaces[space];
        let mut tab = Tab::unloaded(id, url, title, pinned);
        tab.icon = icon;
        tab.profile = profiles::for_page(&tab.url, space.profile.as_deref());
        // Pinned tabs go at the end of the pinned group; new unpinned Today
        // tabs append at the bottom (directly above the `+` button).
        space.insert_tab(tab);
        id
    }

    fn next_tab_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id - 1
    }

    fn space(&self) -> &Space {
        &self.spaces[self.current]
    }

    /// The current space's tabs.
    fn tabs(&self) -> &[Tab] {
        &self.spaces[self.current].tabs
    }

    fn tabs_mut(&mut self) -> &mut Vec<Tab> {
        &mut self.spaces[self.current].tabs
    }

    fn pinned_count(&self) -> usize {
        self.space().pinned_count()
    }

    /// Where a tab is in the current space.
    fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs().iter().position(|tab| tab.id == id)
    }

    /// What the History menu calls the tabs closed last, most recent first.
    /// A private window says nothing: the menu bar outlives it.
    pub(super) fn recently_closed(&self) -> Vec<String> {
        if self.is_private() || self.is_agent() {
            return Vec::new();
        }
        let closed = self
            .closed
            .iter()
            .rev()
            .take(crate::actions::RECENTLY_CLOSED);
        closed
            .map(|entry| {
                let name = if entry.title.trim().is_empty() {
                    &entry.url
                } else {
                    &entry.title
                };
                // A menu as wide as a long title pushes off the screen.
                let mut short: String = name.chars().take(60).collect();
                if name.chars().count() > 60 {
                    short.push('…');
                }
                short
            })
            .collect()
    }

    /// Brings back a closed tab, counted from the one closed last.
    fn reopen_closed(&mut self, back: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.closed.len().checked_sub(back + 1) else {
            return;
        };
        let entry = self.closed.remove(at);
        if let Some(removed) = take_closed_tab_by_id(&mut self.undo_closed, entry.close_id) {
            if let Some(old) = removed.tab.favicon {
                drop_image_deferred(old, cx);
            }
            self.hold_undo_key(cx);
        }
        self.open_tab(entry.url, window, cx);
        cx.notify();
    }

    /// The space a favorite in `profile` goes to when it comes from somewhere
    /// that has no spaces of its own: the first in that profile, or else the
    /// one showing.
    fn favorite_home(&self, profile: Option<&str>) -> usize {
        let profile = profile.unwrap_or_default();
        self.spaces
            .iter()
            .position(|space| space.profile.as_deref().unwrap_or_default() == profile)
            .unwrap_or(self.current)
    }

    /// Where a tab is in the current space's favorites.
    fn favorite_index(&self, id: u64) -> Option<usize> {
        self.space().favorites.iter().position(|tab| tab.id == id)
    }

    /// Which space has a tab as a favorite, and where in its favorites.
    fn find_favorite(&self, id: u64) -> Option<(usize, usize)> {
        self.spaces.iter().enumerate().find_map(|(space, s)| {
            s.favorites
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| (space, index))
        })
    }

    /// Every tab there is, each space's favorites first.
    fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.spaces
            .iter()
            .flat_map(|space| space.favorites.iter().chain(&space.tabs))
    }

    /// The tabs that can show without changing space.
    fn tabs_in_view(&self) -> impl Iterator<Item = &Tab> {
        self.space().favorites.iter().chain(self.tabs())
    }

    fn in_view(&self, id: u64) -> bool {
        self.tabs_in_view().any(|tab| tab.id == id)
    }

    /// Which space a tab is in, and where in its tabs. Favorites are not
    /// among them: see `find_favorite`.
    fn find_tab(&self, id: u64) -> Option<(usize, usize)> {
        self.spaces.iter().enumerate().find_map(|(space, s)| {
            s.tabs
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| (space, index))
        })
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.spaces
            .iter_mut()
            .flat_map(|space| space.favorites.iter_mut().chain(&mut space.tabs))
            .find(|tab| tab.id == id)
    }

    pub(crate) fn tab_context_snapshot(
        &self,
        id: u64,
        cx: &App,
    ) -> Option<(u64, String, String, Option<Entity<Webview>>)> {
        let (space_idx, tab) = if let Some((s, i)) = self.find_favorite(id) {
            (s, &self.spaces[s].favorites[i])
        } else if let Some((s, i)) = self.find_tab(id) {
            (s, &self.spaces[s].tabs[i])
        } else {
            return None;
        };
        Some((
            self.spaces[space_idx].id,
            tab.title(cx),
            tab.url(cx),
            tab.webview.clone(),
        ))
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.active
            .and_then(|id| self.tabs_in_view().find(|tab| tab.id == id))
    }

    fn active_webview(&self) -> Option<Entity<Webview>> {
        self.active_tab().and_then(|tab| tab.webview.clone())
    }

    /// How a page of Orbit's is set up, whatever window it ends up in.
    fn page_options(url: &str) -> WebviewOptions {
        WebviewOptions {
            // The page is Chromium's own native view, as in Chrome: scrolling,
            // resizing and input are native. ORBIT_OSR=1 renders off-screen and
            // draws the page with gpui instead.
            windowed: cfg!(target_os = "macos") && crate::dev::var("ORBIT_OSR").is_err(),
            reserved_shortcuts: crate::actions::browser_shortcuts(),
            // Off-screen only. Zero-copy: CEF renders into an IOSurface that
            // gpui draws directly (our vendored gpui handles BGRA surfaces).
            // ORBIT_CPU_FRAMES=1 copies every frame through the CPU instead.
            accelerated: cfg!(target_os = "macos") && crate::dev::var("ORBIT_CPU_FRAMES").is_err(),
            // The page is the card: same 12px rounding, no border around it,
            // so no sliver of anything shows at its corners.
            corner_radius: PAGE_RADIUS,
            context_menu: Some(page_ui::context_menu),
            answers_requests: true,
            ..WebviewOptions::url(url)
        }
    }

    pub(super) fn space_should_persist(&self, space_id: u64) -> bool {
        self.spaces
            .iter()
            .find(|space| space.id == space_id)
            .is_none_or(Space::should_persist)
    }

    pub(super) fn tab_controlled_space_id(&self, tab_id: u64) -> Option<u64> {
        let (space_idx, _) = self
            .find_tab(tab_id)
            .or_else(|| self.find_favorite(tab_id))?;
        let space = self.spaces.get(space_idx)?;
        space.is_agent_controlled().then_some(space.id)
    }

    fn is_osr_agent_tab(&self, tab_id: u64) -> bool {
        let Some((space_idx, tab_idx)) = self.find_tab(tab_id) else {
            return false;
        };
        let Some(space) = self.spaces.get(space_idx) else {
            return false;
        };
        space.is_agent_controlled()
            && space
                .tabs
                .get(tab_idx)
                .is_some_and(|tab| tab.origin == TabOrigin::Agent)
    }

    /// Logical bounds for a background OSR agent tab before it has been painted
    /// in GPUI, matching the real page area so `outerH > innerH` holds for
    /// stealth checks and screenshots match the real viewport.
    fn agent_osr_bounds(&self, window: &Window) -> Bounds<Pixels> {
        let area = self.page_area();
        if f32::from(area.size.width) > 1. && f32::from(area.size.height) > 1. {
            return area;
        }
        let vp = window.viewport_size();
        let sidebar = if self.show_sidebar && !self.is_top_tabs() {
            self.visible_sidebar_width.max(SIDEBAR_MIN_WIDTH)
        } else {
            0.
        };
        let top = TITLEBAR_HEIGHT + top_tabs::top_tabs_extra_y(self.is_top_tabs());
        let width = (f32::from(vp.width) - sidebar).max(320.);
        let height = (f32::from(vp.height) - top - 56.).max(240.);
        Bounds {
            origin: point(px(sidebar), px(top)),
            size: size(px(width), px(height)),
        }
    }

    fn build_webview(
        &self,
        tab_id: u64,
        url: &str,
        profile: Option<&str>,
        hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Webview> {
        let agent_tab = self.is_agent() || self.is_osr_agent_tab(tab_id);
        let options = WebviewOptions {
            // An agent's OSR page stays unhidden in CEF so it keeps painting
            // IOSurface frames and running timers in the background without
            // creating a native NSView over the user's active space.
            hidden: if agent_tab { false } else { hidden },
            // An agent's page is drawn by gpui, not in a view of Chromium's
            // own: it goes on drawing while the window or space is behind
            // others, at a size that stays put, so what the agent reads does
            // not depend on what is in front.
            windowed: Self::page_options(url).windowed && !agent_tab,
            engine: if agent_tab {
                gpui_cef::Engine::Chromium
            } else {
                self.engine_at(url)
            },
            ephemeral: self.is_private(),
            ephemeral_store: self.links.private.clone(),
            profile: profile.and_then(profiles::folder),
            context_menu: Some(if self.is_private() {
                page_ui::private_context_menu
            } else {
                page_ui::context_menu
            }),
            initial_bounds: agent_tab.then(|| self.agent_osr_bounds(window)),
            eager_agent_bridge: agent_tab,
            ..Self::page_options(url)
        };
        let webview = cx.new(|cx| Webview::new(window, cx, options));
        let space_id = self
            .spaces
            .iter()
            .find(|space| {
                space
                    .tabs
                    .iter()
                    .chain(space.favorites.iter())
                    .any(|tab| tab.id == tab_id)
            })
            .map(|space| space.id)
            .unwrap_or_else(|| self.space().id);
        webview
            .read(cx)
            .set_adblock_enabled(self.effective_space_adblock(space_id));
        // Before the page has gone anywhere: CEF asks only once the pump runs.
        if let Some(filter) = self.agent_nav_filter_for_tab(tab_id) {
            webview.read(cx).set_navigation_filter(Some(filter));
        }
        Self::watch_webview(tab_id, &webview, window, cx);
        webview
    }

    /// Hooks a tab up to its page, new or adopted.
    fn watch_webview(
        tab_id: u64,
        webview: &Entity<Webview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Repaint the chrome when the title, URL, load state, or icon changes,
        // and remember the icon on the tab.
        cx.observe(webview, move |this, webview, cx| {
            if let Some(icon) = webview.read(cx).favicon() {
                if let Some(tab) = this.tab_mut(tab_id) {
                    let changed = tab
                        .favicon
                        .as_ref()
                        .is_none_or(|old| !Arc::ptr_eq(old, &icon));
                    if changed {
                        if let Some(old) = tab.favicon.replace(icon) {
                            drop_image_deferred(old, cx);
                        }
                        // A pinned site's icon is kept for the next launch.
                        if tab.pinned {
                            this.save_spaces(cx);
                        }
                    }
                }
            }
            cx.notify()
        })
        .detach();
        // A streaming site's page is WebKit's, and any other Chromium's: the
        // tab changes engine as it goes from one to the other.
        cx.observe_in(webview, window, move |this, webview, window, cx| {
            this.follow_engine(tab_id, &webview, window, cx)
        })
        .detach();
        Self::watch_calls(tab_id, webview, cx);
        Self::watch_page(tab_id, webview, window, cx);
        Self::watch_sharing(tab_id, webview, window, cx);
        Self::watch_split_focus(tab_id, webview, window, cx);
    }

    /// Marks a tab as hidden in the background, starting its monotonic
    /// inactive clock if not already running.
    pub(super) fn mark_tab_hidden(&mut self, id: u64) {
        if let Some(tab) = self.tab_mut(id) {
            tab.inactive_since.get_or_insert_with(Instant::now);
        }
    }

    /// Marks a tab as actively shown, clearing its inactive clock and any
    /// pending idle/pressure probe.
    pub(super) fn mark_tab_active(&mut self, id: u64) {
        if let Some(tab) = self.tab_mut(id) {
            tab.last_used = crate::session::unix_now();
            tab.inactive_since = None;
        }
        self.idle.clear_pending_probe(id);
    }

    /// Marks a background tab as explicitly woken, resetting its idle clocks so
    /// it stays loaded for a full interval.
    pub(super) fn mark_tab_woken(&mut self, id: u64) {
        if let Some(tab) = self.tab_mut(id) {
            tab.last_used = crate::session::unix_now();
            tab.inactive_since = Some(Instant::now());
        }
        self.idle.clear_pending_probe(id);
    }

    /// Shows a tab, loading it first if it has never been opened. A tab in
    /// another space switches to that space.
    fn activate(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.favorite_index(id).is_none() {
            let found = self.find_tab(id).or_else(|| self.find_favorite(id));
            let Some((space, _)) = found else {
                return;
            };
            if space != self.current {
                self.enter_space(space, Some(id), window, cx);
                return;
            }
        }
        if !self.profile_ready_for(id, window, cx) {
            return;
        }
        // Whatever was asked for last is what shows.
        self.waiting_for_profile = None;
        let prev_shown = if self.active != Some(id) && !self.tabs_together(self.active, id) {
            self.visible_pane_ids()
        } else {
            Vec::new()
        };
        if self.active != Some(id) {
            self.close_find(window, cx);
            self.close_space_editor(window, cx);
            // Later: the hubs reach back into this window.
            cx.defer(extensions::close_popups);
            if !self.tabs_together(self.active, id) {
                self.float_videos_showing(cx);
                if let Some(previous) = self.active_webview() {
                    let keep_osr_visible = self.spaces[self.current].is_agent_controlled()
                        && !previous.read(cx).is_windowed();
                    if !keep_osr_visible {
                        previous.read(cx).set_hidden(true);
                    }
                }
            }
        }

        let is_unloaded_ntp = self.tab_mut(id).is_some_and(|tab| {
            tab.webview.is_none() && tab.resume_url.is_none() && is_new_tab_url(&tab.url)
        });
        let focus_target = if is_unloaded_ntp {
            if let Some(tab) = self.tab_mut(id) {
                tab.last_used = crate::session::unix_now();
            }
            self.ensure_ntp_search_input_for(ntp::NtpDraftKey::Tab(id), cx);
            self.ntp
                .ensure_draft(ntp::NtpDraftKey::Tab(id), cx)
                .search_focus
                .clone()
        } else {
            let Some(webview) = self.load_tab(id, self.spaces_overview, window, cx) else {
                return;
            };
            // A dead page stays hidden behind the recovery card.
            let crashed = self.tab_mut(id).is_some_and(|tab| {
                tab.last_used = crate::session::unix_now();
                tab.crashed.is_some()
            });
            webview
                .read(cx)
                .set_hidden(webview_should_be_hidden(crashed, self.spaces_overview));
            webview.focus_handle(cx)
        };
        // What the person shows is not the agent's target: only the agent's
        // own calls move `control.active_tab`.
        self.active = Some(id);
        for prev_id in prev_shown {
            if !self.shows_tab(prev_id) {
                self.mark_tab_hidden(prev_id);
            }
        }
        for shown_id in self.visible_pane_ids() {
            self.mark_tab_active(shown_id);
        }
        // A tab has been chosen in this run: the one that came back asleep
        // is no longer what to show next time.
        self.session.a_tab_was_shown();
        self.land_videos_showing(cx);
        self.page_ui.audio.tab_shown(id);
        self.recent.retain(|recent| *recent != id);
        self.recent.insert(0, id);
        if self.command_bar.is_none() && !self.spaces_overview {
            window.focus(&focus_target, cx);
        }
        self.sync_current_takeover_overlay(window, cx);
        cx.notify();
    }

    /// A tab's page, loaded if it has never been opened.
    fn load_tab(
        &mut self,
        id: u64,
        hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Webview>> {
        let tab = self.tab_mut(id)?;
        if let Some(webview) = &tab.webview {
            return Some(webview.clone());
        }
        // A tab put to sleep picks up where it was.
        let url = tab.resume_url.take().unwrap_or_else(|| tab.url.clone());
        if is_new_tab_url(&url) {
            return None;
        }
        let profile = tab.profile.clone();
        let webview = self.build_webview(id, &url, profile.as_deref(), hidden, window, cx);
        if let Some(tab) = self.tab_mut(id) {
            tab.webview = Some(webview.clone());
        }
        Some(webview)
    }

    fn open_tab(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.add_tab(url, String::new(), "world", false);
        self.activate(id, window, cx);
    }

    /// Opens a fresh New Tab Page tab, dismissing open overlays and focusing
    /// the NTP search box.
    fn open_new_tab_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command_bar(cx);
        self.close_spaces_overview(window, cx);
        let id = self.add_tab(NEW_TAB_URL.to_string(), String::new(), "world", false);
        self.activate(id, window, cx);
    }

    /// Navigates the active tab in place when it is an unloaded NTP tab,
    /// returning `true` if handled.
    pub(super) fn navigate_active_new_tab(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active_id) = self.active else {
            return false;
        };
        let is_favorite = self.favorite_index(active_id).is_some();
        let handled = self
            .tab_mut(active_id)
            .is_some_and(|tab| apply_new_tab_navigation(tab, url, is_favorite));
        if !handled {
            return false;
        }
        self.ntp.remove_tab(active_id);
        self.activate(active_id, window, cx);
        true
    }

    /// Opens what a tab shows in a new Today tab right after it, or at the
    /// bottom of Today for a pinned tab or favorite, and switches to it. Its
    /// back and forward history stays behind.
    fn duplicate_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.all_tabs().find(|tab| tab.id == id) else {
            return;
        };
        let (url, title, icon) = (tab.url(cx), tab.title(cx), tab.icon);
        let (favicon, profile) = (tab.favicon.clone(), tab.profile.clone());
        let space = self.find_tab(id).map_or(self.current, |(space, _)| space);
        let new_id = self.next_tab_id();
        let mut copy = Tab::unloaded(new_id, url, title, false);
        copy.icon = icon;
        copy.favicon = favicon;
        copy.profile = profile;
        let tabs = &mut self.spaces[space].tabs;
        let at = tabs
            .iter()
            .position(|tab| tab.id == id && !tab.pinned)
            .map_or(tabs.len(), |index| index + 1);
        tabs.insert(at, copy);
        self.activate(new_id, window, cx);
    }

    /// Cmd-W. An unpinned tab goes away (Cmd-Shift-T brings it back); a pinned
    /// tab or favorite stays in the sidebar but unloads and returns to its
    /// pinned URL.
    fn close_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_page_to_close(id, window, cx) {
            return;
        }
        self.close_tab_without_asking(id, window, cx);
    }

    /// `close_tab` once the page has had its say, or for an agent's close,
    /// which cannot wait on one: the same unload-or-remove, Cmd-Shift-T and
    /// Cmd-Z as Cmd-W.
    fn close_tab_without_asking(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        crate::agent::pinned_context::unpin(id, cx);
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        if !tab.pinned {
            self.remove_tab(id, window, cx);
            return;
        }
        if let Some(webview) = tab.webview.take() {
            webview.read(cx).set_hidden(true);
        }
        tab.resume_url = None;
        tab.crashed = None;
        self.ntp.remove_tab(id);
        self.page_ui.requests.clear_closing(id);
        // Its other half would load it right back.
        if self.links.splits.has_tab(id) {
            self.remove_from_split(id, Some(window), cx);
        } else {
            self.links.splits.leave(id);
        }
        self.leave_tab(id, window, cx);
    }

    /// Removes a tab after asking its page's `beforeunload` handler first.
    fn remove_tab_asking(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_page_to_close_with(id, page_requests::CloseKind::Remove, window, cx) {
            return;
        }
        self.remove_tab(id, window, cx);
    }

    /// Takes a tab out of the sidebar for good, pinned or not. Cmd-Shift-T
    /// brings it back, as a Today tab.
    fn remove_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.page_ui.requests.clear_closing(id);
        self.ntp.remove_tab(id);
        crate::agent::pinned_context::unpin(id, cx);
        if self.links.splits.has_tab(id) {
            self.remove_from_split(id, Some(window), cx);
        }
        let (tab, space, favorite, index) = if let Some((space, index)) = self.find_favorite(id) {
            (
                self.spaces[space].favorites.remove(index),
                space,
                true,
                index,
            )
        } else if let Some((space, index)) = self.find_tab(id) {
            (self.spaces[space].tabs.remove(index), space, false, index)
        } else {
            return;
        };
        if let Some(webview) = tab.webview.as_ref() {
            webview.read(cx).set_hidden(true);
        }
        let url = tab.url(cx);
        let close_id = self.push_closed(url, tab.title(cx));
        self.leave_tab(id, window, cx);
        let pinned = tab.pinned;
        let closed = ClosedTab {
            close_id,
            tab: tab.without_its_page(cx),
            space: self.spaces[space].id,
            favorite,
            index,
        };
        self.remember_closed(UndoBatchKind::CloseTab, vec![closed], cx);
        if pinned {
            self.save_spaces(cx);
            self.show_toast(
                t("已移除。按 ⌘Z 可撤销。", "Removed. ⌘Z brings it back."),
                cx,
            );
        }
        self.sync_current_takeover_overlay(window, cx);
    }

    fn push_closed(&mut self, url: String, title: String) -> u64 {
        let close_id = self.next_close_id;
        self.next_close_id += 1;
        self.recent_cleared_urls.remove(&url);
        self.closed.push(ClosedEntry {
            close_id,
            url,
            title,
        });
        cap_closed(&mut self.closed, CLOSED_KEPT);
        close_id
    }

    /// Cleans up per-tab runtime state (pinned agent context, splits, MRU,
    /// floating PiP, tab lock, DevTools session, and hidden webview) when a
    /// tab's page is discarded outside the interactive `close_tab` flow.
    fn teardown_tab_page(&mut self, tab: &Tab, cx: &mut Context<Self>) {
        let id = tab.id;
        self.ntp.remove_tab(id);
        crate::agent::pinned_context::unpin(id, cx);
        self.links.splits.leave(id);
        self.recent.retain(|recent| *recent != id);
        self.floated.remove(&id);
        crate::agent::tools::evict_tab_lock(id);
        if let Some(webview) = tab.webview.as_ref() {
            if let Some(target) = webview.read(cx).target_id() {
                crate::agent::page::Page::evict(&target);
            }
            webview.read(cx).set_hidden(true);
        }
    }

    fn drop_closed_batch_favicons(batch: Vec<ClosedTab>, cx: &mut App) {
        for closed in batch {
            if let Some(old) = closed.tab.favicon {
                drop_image_deferred(old, cx);
            }
        }
    }

    /// Keeps what one act closed, for Cmd-Z, and takes Cmd-Z from the pages
    /// for it: until the user types into one, where it is theirs to undo
    /// what they wrote.
    fn remember_closed(
        &mut self,
        kind: UndoBatchKind,
        tabs: Vec<ClosedTab>,
        cx: &mut Context<Self>,
    ) {
        if tabs.is_empty() {
            return;
        }
        self.undo_closed.push(UndoBatch { kind, tabs });
        let over = self.undo_closed.len().saturating_sub(UNDO_CLOSED_KEPT);
        for batch in self.undo_closed.drain(..over) {
            Self::drop_closed_batch_favicons(batch.tabs, cx);
        }
        self.hold_undo_key(cx);
    }

    /// Takes Cmd-Z from the pages while there is a close to undo, and gives
    /// it back when there is none.
    fn hold_undo_key(&self, cx: &mut Context<Self>) {
        let keys: &[String] = if self.undo_closed.is_empty() {
            &[]
        } else {
            &["secondary-z".to_string()]
        };
        if let Some(engine) = cx.try_global::<crate::Engine>() {
            engine.0.reserve_until_typing(keys);
        }
    }

    /// Cmd-Z. In one of the browser's own fields, and in a page that has
    /// been typed in since the last close, it undoes what was written.
    /// Otherwise it undoes the last close, as Arc does.
    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.in_a_field(window) && !self.undo_closed.is_empty() {
            let still_held = cx
                .try_global::<crate::Engine>()
                .is_some_and(|engine| engine.0.reserved_until_typing());
            if still_held {
                self.undo_close(window, cx);
                return;
            }
            // Typed in a page since: those closes are behind the user now.
            for batch in self.undo_closed.drain(..) {
                Self::drop_closed_batch_favicons(batch.tabs, cx);
            }
        }
        self.edit(EditCommand::Undo, window, cx);
    }

    /// Puts back what the last close took out, where it was. One tab comes
    /// back showing; the tabs of a Clear come back behind the one showing.
    fn undo_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(batch) = self.undo_closed.pop() else {
            return;
        };
        let focus_restored = should_focus_restored_batch(batch.kind, batch.tabs.len());
        let close_ids: Vec<u64> = batch.tabs.iter().map(|tab| tab.close_id).collect();
        let mut back = None;
        let mut saved = false;
        for closed in batch.tabs {
            // Its space may have been deleted since.
            let Some(space) = self
                .spaces
                .iter()
                .position(|space| space.id == closed.space)
            else {
                if let Some(old) = closed.tab.favicon {
                    drop_image_deferred(old, cx);
                }
                continue;
            };
            let id = self.next_tab_id();
            let mut tab = Tab { id, ..closed.tab };
            let space = &mut self.spaces[space];
            if tab
                .folder
                .is_some_and(|folder| !space.folders.iter().any(|f| f.id == folder))
            {
                tab.folder = None;
            }
            saved |= tab.pinned || closed.favorite;
            if closed.favorite {
                let at = closed.index.min(space.favorites.len());
                space.favorites.insert(at, tab);
            } else {
                // Pins stay above Today, whatever has moved since.
                let pins = space.tabs.iter().take_while(|tab| tab.pinned).count();
                let at = if tab.pinned {
                    closed.index.min(pins)
                } else {
                    closed.index.clamp(pins, space.tabs.len())
                };
                space.tabs.insert(at, tab);
            }
            back = Some(id);
        }
        remove_closed_ids(&mut self.closed, &close_ids);
        self.hold_undo_key(cx);
        if saved {
            self.save_spaces(cx);
        }
        if let (true, Some(id)) = (focus_restored, back) {
            self.activate(id, window, cx);
        }
        cx.notify();
    }

    /// Moves on from a tab that was just unloaded or removed.
    fn leave_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.recent.retain(|recent| *recent != id);
        // Its page, and any video floating from it, went with it.
        self.floated.remove(&id);
        if self.active == Some(id) {
            self.active = None;
            self.close_find(window, cx);
            self.activate_most_recent(window, cx);
        }
        cx.notify();
    }

    fn most_recent_tab_in_view(&self) -> Option<u64> {
        self.recent.iter().copied().find(|id| {
            self.tabs_in_view()
                .any(|tab| tab.id == *id && (tab.webview.is_some() || !tab.pinned))
        })
    }

    /// After the active tab goes away, fall back to the last tab used in this
    /// space that is still loaded, or is a Today tab that only slept or was
    /// restored. With none left the window shows its empty state.
    fn activate_most_recent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.most_recent_tab_in_view() {
            Some(id) => self.activate(id, window, cx),
            None => window.focus(&self.root_focus, cx),
        }
    }

    fn activate_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.sidebar_order().get(index).copied() {
            self.activate(id, window, cx);
        }
    }

    /// Cmd-Opt-Down and Cmd-Opt-Up: the next or previous tab in sidebar order.
    fn cycle_tabs(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.sidebar_order();
        if order.is_empty() {
            return;
        }
        let len = order.len() as isize;
        // With no tab active, start just outside the list so the first step
        // lands on the first tab going down, or the last going up.
        let shown = self.active.and_then(|id| {
            let partner = self.links.splits.partner(id);
            order
                .iter()
                .position(|tab| *tab == id || Some(*tab) == partner)
        });
        let current = match shown {
            Some(index) => index as isize,
            None if step > 0 => -1,
            None => 0,
        };
        let next = (current + step).rem_euclid(len) as usize;
        self.activate_index(next, window, cx);
    }

    /// Puts a tab of the current space, or one of its favorites, at `to` in
    /// its favorites.
    fn move_to_favorites(&mut self, id: u64, to: usize, cx: &mut Context<Self>) {
        let tab = if let Some(from) = self.favorite_index(id) {
            self.spaces[self.current].favorites.remove(from)
        } else if let Some(from) = self.index_of(id) {
            let mut tab = self.tabs_mut().remove(from);
            if !tab.pinned {
                // Closing a favorite takes it back to where it was added.
                tab.url = tab.url(cx);
                tab.title = tab.title(cx);
            }
            tab.pinned = true;
            tab.folder = None;
            tab
        } else {
            return;
        };
        let favorites = &mut self.spaces[self.current].favorites;
        favorites.insert(to.min(favorites.len()), tab);
        cx.notify();
    }

    /// Turns a favorite into a pin of the current space, at the end of its
    /// pins. Says whether `id` was a favorite.
    fn unfavorite(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.favorite_index(id) else {
            return false;
        };
        let mut tab = self.spaces[self.current].favorites.remove(index);
        let profile = self.space().profile.clone();
        if self.change_tab_profile(&mut tab, profile, cx) {
            self.show_toast(
                t(
                    "将在当前空间的配置文件中重新加载。",
                    "It reloads in this Space's profile.",
                ),
                cx,
            );
        }
        let boundary = self.pinned_count();
        self.tabs_mut().insert(boundary, tab);
        cx.notify();
        true
    }

    /// Moves a tab to `slot`, pinning, unpinning or favoriting it to match
    /// where it lands. Pinned tabs always stay ahead of Today's.
    fn move_tab(&mut self, id: u64, slot: DropSlot, cx: &mut Context<Self>) {
        match slot {
            DropSlot::Favorite(target) if target == id => return,
            DropSlot::Favorite(target) => {
                if let Some(to) = self.favorite_index(target) {
                    self.move_to_favorites(id, to, cx);
                }
                return;
            }
            DropSlot::FavoritesEnd => {
                self.move_to_favorites(id, usize::MAX, cx);
                return;
            }
            DropSlot::Folder(folder) => {
                self.move_tab_into_folder(id, folder, cx);
                return;
            }
            _ => {}
        }
        self.unfavorite(id, cx);
        let Some(from) = self.index_of(id) else {
            return;
        };
        let was_pinned = self.tabs()[from].pinned;
        // Pinned tabs other than the one moving.
        let other_pinned = self.pinned_count().saturating_sub(was_pinned as usize);
        // Where the tab ends up, as an index into the list once it is moved.
        let (to, pinned) = match slot {
            DropSlot::Favorite(_) | DropSlot::FavoritesEnd | DropSlot::Folder(_) => return,
            DropSlot::Tab(target) if target == id => return,
            DropSlot::Tab(target) => match self.index_of(target) {
                // Taking the target's index lands before it when moving up and
                // after it when moving down: either way, in its place.
                Some(to) => (to, self.tabs()[to].pinned),
                None => return,
            },
            DropSlot::PinnedStart => (0, true),
            DropSlot::PinnedEnd => (other_pinned, true),
            DropSlot::TodayStart => (other_pinned, false),
            DropSlot::TodayEnd => (self.tabs().len() - 1, false),
        };
        let to = if pinned {
            to.min(other_pinned)
        } else {
            to.max(other_pinned)
        };
        // On another tab it joins that tab's folder; anywhere else, none.
        let folder = match slot {
            DropSlot::Tab(target) => self.folder_of(target),
            _ => None,
        };
        if to == from && pinned == was_pinned && folder == self.tabs()[from].folder {
            return;
        }
        let mut tab = self.tabs_mut().remove(from);
        if pinned && !was_pinned {
            // Closing a pinned tab takes it back to where it was pinned.
            tab.url = tab.url(cx);
            tab.title = tab.title(cx);
        }
        log::debug!(target: "tabs", "move tab {id} from {from} to {to}, pinned {was_pinned} -> {pinned}");
        tab.pinned = pinned;
        tab.folder = folder;
        let tabs = self.tabs_mut();
        tabs.insert(to.min(tabs.len()), tab);
        self.settle_pins();
        cx.notify();
    }

    /// While a tab is dragged over `slot`, move it there.
    fn drag_tab_over(&mut self, dragged: u64, slot: DropSlot, cx: &mut Context<Self>) {
        if self.dragging_tab != Some(dragged) {
            self.dragging_tab = Some(dragged);
            cx.notify();
        }
        self.move_tab(dragged, slot, cx);
    }

    fn end_tab_drag(&mut self, cx: &mut Context<Self>) {
        if self.dragging_tab.take().is_some() {
            // The drag may have pinned, unpinned, favorited, or reordered.
            self.save_spaces(cx);
            cx.notify();
        }
    }

    /// Keeps the spaces and their pinned tabs for the next launch, and tells
    /// the other windows. The other windows hear now; the file is written a
    /// moment later off the main thread, once for a burst of changes (see
    /// `prefs::queue_spaces`), and on the way out (`finish_session`).
    fn save_spaces(&self, cx: &mut Context<Self>) {
        if self.is_private() || self.is_agent() {
            return;
        }
        let spaces = self.saved_spaces(cx);
        let saved_current = self
            .spaces
            .iter()
            .take(self.current)
            .filter(|space| space.should_persist())
            .count()
            .min(spaces.len().saturating_sub(1));
        if crate::prefs::queue_spaces(spaces.clone(), saved_current) {
            let executor = cx.background_executor().clone();
            cx.background_executor()
                .spawn(async move {
                    executor.timer(session::SAVE_DELAY).await;
                    crate::prefs::flush_spaces();
                })
                .detach();
        }
        Self::publish_spaces(spaces, cx);
    }

    /// Saves the spaces now, for an import to know whether it can stay.
    fn write_spaces(&self, cx: &mut Context<Self>) -> Result<(), String> {
        let spaces = self.saved_spaces(cx);
        let saved_current = self
            .spaces
            .iter()
            .take(self.current)
            .filter(|space| space.should_persist())
            .count()
            .min(spaces.len().saturating_sub(1));
        crate::prefs::set_spaces(&spaces, saved_current)?;
        Self::publish_spaces(spaces, cx);
        Ok(())
    }

    fn saved_spaces(&self, app: &App) -> Vec<crate::prefs::SavedSpace> {
        let saved_pin = |tab: &Tab| crate::prefs::SavedPin {
            // A pinned tab's own URL is where it was pinned, which is where
            // it goes back to; not wherever it has browsed since.
            url: tab.url.clone(),
            title: tab.title(app),
            name: tab.name.clone(),
            favicon: tab.favicon.clone(),
            folder: tab.folder,
            profile: tab.profile.clone(),
        };
        self.spaces
            .iter()
            .filter(|space| space.should_persist())
            .map(|space| crate::prefs::SavedSpace {
                id: space.id,
                name: space.name.clone(),
                icon: space.icon.clone(),
                theme: space.theme.clone(),
                pins: space
                    .tabs
                    .iter()
                    .filter(|tab| tab.pinned)
                    .map(saved_pin)
                    .collect(),
                favorites: space.favorites.iter().map(saved_pin).collect(),
                folders: space.saved_folders(),
                pins_collapsed: space.pins_collapsed,
                profile: space.profile.clone(),
            })
            .collect()
    }

    /// A thin place to drop a tab on the edge between two rows, `top` from
    /// where it stands in the list. It has no height in the list, and takes
    /// back the gap a child of the list is given.
    fn edge_drop_zone(slot: DropSlot, top: f32, cx: &mut Context<Self>) -> Div {
        let zone = div().absolute().top(px(top)).left_0().w_full().h(px(10.));
        div()
            .relative()
            .flex_shrink_0()
            .h(px(0.))
            .mb(px(-2.))
            .child(Self::tab_drop_zone(zone, slot, cx))
    }

    /// Makes an element in the sidebar a place tabs can be dragged to.
    fn tab_drop_zone<E: InteractiveElement>(
        element: E,
        slot: DropSlot,
        cx: &mut Context<Self>,
    ) -> E {
        element
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                    let (at, row) = (event.event.position, event.bounds);
                    if !row.contains(&at) {
                        if let DropSlot::Tab(target) = slot {
                            this.drag_tab_off_row(target, cx);
                        }
                        return;
                    }
                    let dragged = event.drag(cx).id;
                    // A tab takes another's place once it is most of the
                    // way across its row. Resting on the middle of it, it
                    // is there to split with it.
                    if let DropSlot::Tab(target) = slot {
                        let down = (at.y - row.top()) / row.size.height;
                        let across = (at.x - row.left()) / row.size.width;
                        if !this.drag_tab_onto_row(dragged, target, down, across, cx) {
                            return;
                        }
                    }
                    this.drag_tab_over(dragged, slot, cx);
                }),
            )
            .on_drop(cx.listener(|this, _: &DraggedTab, window, cx| {
                this.drop_tab_on_row(window, cx);
                this.end_tab_drag(cx);
            }))
            .on_drop(
                cx.listener(move |this, dragged: &folders::DraggedFolder, _, cx| {
                    this.drop_folder(dragged.id(), slot, cx)
                }),
            )
    }

    /// Pins or unpins a tab of the current space. A favorite becomes a pin.
    fn toggle_pin(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.unfavorite(id, cx) {
            self.save_spaces(cx);
            self.show_toast(t("已移至固定标签页", "Moved to Pinned"), cx);
            return;
        }
        let Some(index) = self.index_of(id) else {
            return;
        };
        let mut tab = self.tabs_mut().remove(index);
        tab.pinned = !tab.pinned;
        tab.folder = None;
        if tab.pinned {
            // Closing a pinned tab takes it back to where it was pinned.
            tab.url = tab.url(cx);
            tab.title = tab.title(cx);
        }
        let pinned = tab.pinned;
        let boundary = self.pinned_count();
        self.tabs_mut().insert(boundary, tab);
        self.save_spaces(cx);
        self.show_toast(
            if pinned {
                t("已固定", "Pinned")
            } else {
                t("已取消固定", "Unpinned")
            },
            cx,
        );
    }

    fn add_to_favorites(&mut self, id: u64, cx: &mut Context<Self>) {
        self.move_to_favorites(id, usize::MAX, cx);
        self.save_spaces(cx);
        self.show_toast(t("已添加到收藏夹", "Added to Favorites"), cx);
    }

    /// Closes the unpinned tabs of this space, all but the one showing.
    fn clear_unpinned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let space = self.spaces[self.current].id;
        let origin_active = self.active;
        let mut candidate_ids = Vec::new();
        let mut pages = Vec::new();
        for tab in &self.spaces[self.current].tabs {
            if tab.pinned || self.shows_tab(tab.id) {
                continue;
            }
            candidate_ids.push(tab.id);
            if tab.crashed.is_none() {
                if let Some(webview) = tab.webview.clone() {
                    pages.push((tab.id, webview));
                }
            }
        }
        if candidate_ids.is_empty() {
            return;
        }
        match self.ask_batch_pages_to_leave(pages, window, cx) {
            leaving::BatchLeave::Immediate => {
                self.clear_unpinned_now(space, &candidate_ids, origin_active, window, cx);
            }
            leaving::BatchLeave::Wait(rx) => {
                cx.spawn_in(window, async move |this, cx| {
                    if rx.await == Ok(true) {
                        this.update_in(cx, |this, window, cx| {
                            this.clear_unpinned_now(
                                space,
                                &candidate_ids,
                                origin_active,
                                window,
                                cx,
                            );
                        })
                        .ok();
                    }
                })
                .detach();
            }
            leaving::BatchLeave::Busy => {}
        }
    }

    fn clear_unpinned_now(
        &mut self,
        space: u64,
        candidate_ids: &[u64],
        origin_active: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(space_idx) = self.spaces.iter().position(|s| s.id == space) else {
            return;
        };
        let mut cleared = 0;
        let mut index = 0;
        let mut removed_active = false;
        let mut undo = Vec::new();
        while index < self.spaces[space_idx].tabs.len() {
            let (pinned, id) = {
                let tab = &self.spaces[space_idx].tabs[index];
                (tab.pinned, tab.id)
            };
            if pinned || !candidate_ids.contains(&id) {
                index += 1;
                continue;
            }
            if self.active == Some(id) {
                removed_active = true;
                self.active = None;
            }
            if self.links.splits.has_tab(id) {
                self.remove_from_split(id, Some(window), cx);
            }
            self.recent.retain(|&r| r != id);
            if self.spaces[space_idx].last_active == Some(id) {
                self.spaces[space_idx].last_active = None;
            }
            let tab = self.spaces[space_idx].tabs.remove(index);
            let url = tab.url(cx);
            let title = tab.title(cx);
            let close_id = self.push_closed(url, title);
            self.teardown_tab_page(&tab, cx);
            if let Some(favicon) = tab.favicon.clone() {
                drop_image_deferred(favicon, cx);
            }
            undo.push(ClosedTab {
                close_id,
                tab: tab.without_its_page(cx),
                space,
                favorite: false,
                // Where it was before any of them went.
                index: index + cleared,
            });
            cleared += 1;
        }
        self.remember_closed(UndoBatchKind::ClearUnpinned, undo, cx);
        if removed_active && self.spaces.get(self.current).map(|s| s.id) == Some(space) {
            let remaining_ids: Vec<u64> = self.spaces[space_idx]
                .favorites
                .iter()
                .chain(&self.spaces[space_idx].tabs)
                .map(|tab| tab.id)
                .collect();
            if let Some(target) = resolve_clear_unpinned_focus(origin_active, &remaining_ids) {
                self.activate(target, window, cx);
            }
        }
        if cleared > 0 {
            self.show_toast(
                tf(
                    || format!("已清除 {cleared} 个标签页。按 ⌘Z 可恢复。"),
                    || {
                        format!(
                            "Cleared {cleared} tab{}. ⌘Z brings {} back.",
                            if cleared == 1 { "" } else { "s" },
                            if cleared == 1 { "it" } else { "them" }
                        )
                    },
                ),
                cx,
            );
        }
        cx.notify();
    }

    // Spaces

    /// Finishes the in-progress space switch transition, closing its signpost,
    /// recording JSONL telemetry, and logging frame-pacing hitch metrics.
    fn finish_space_switch(&mut self, interrupted: bool) {
        let Some(switch) = self.space_switch.take() else {
            return;
        };
        if switch.from_space == switch.to_space {
            return;
        }
        let summary = switch.pacing.summary(Instant::now());
        gpui_cef::perf::signpost_end(
            switch.signpost_id,
            "space_switch",
            &format!(
                "frames={} max_gap={:.1}ms hitches16={}",
                summary.frame_count, summary.max_frame_gap_ms, summary.hitch_16ms
            ),
        );
        if gpui_cef::perf::jsonl_enabled() {
            gpui_cef::perf::record_event(
                "space_switch",
                serde_json::json!({
                    "from_space": switch.from_space,
                    "to_space": switch.to_space,
                    "target_asleep": switch.target_asleep,
                    "interrupted": interrupted,
                    "sync_ms": switch.sync_ms,
                    "preview_ms": switch.preview_ms,
                    "activate_ms": switch.activate_ms,
                    "duration_ms": summary.duration_ms,
                    "frame_count": summary.frame_count,
                    "max_frame_gap_ms": summary.max_frame_gap_ms,
                    "hitch_16ms": summary.hitch_16ms,
                    "hitch_8ms": summary.hitch_8ms,
                    "total_hitch_16ms": summary.total_hitch_16ms,
                }),
            );
        }
        if !interrupted
            && summary.max_frame_gap_ms > 33.3
            && gpui_cef::perf::stall_warnings_enabled()
        {
            log::warn!(
                target: "perf",
                "space switch hitch: max_gap={:.1}ms hitches_16ms={} frames={} sync={:.1}ms (preview={:.1}ms activate={:.1}ms asleep={})",
                summary.max_frame_gap_ms,
                summary.hitch_16ms,
                summary.frame_count,
                switch.sync_ms,
                switch.preview_ms,
                switch.activate_ms,
                switch.target_asleep,
            );
        } else {
            log::debug!(
                target: "perf",
                "space switch: max_gap={:.1}ms hitches_16ms={} frames={} sync={:.1}ms (preview={:.1}ms activate={:.1}ms asleep={} interrupted={})",
                summary.max_frame_gap_ms,
                summary.hitch_16ms,
                summary.frame_count,
                switch.sync_ms,
                switch.preview_ms,
                switch.activate_ms,
                switch.target_asleep,
                interrupted,
            );
        }
    }

    /// Shows another space, and in it `tab` or else the tab it showed last.
    /// The window's color blends into the new space's and its tabs slide in
    /// from the side it is on.
    fn enter_space_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.spaces_overview {
            self.close_spaces_overview(window, cx);
        }
        self.enter_space(index, None, window, cx);
    }

    fn enter_space(
        &mut self,
        index: usize,
        tab: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        log::debug!(target: "input", "enter space {index} from {}, peeking {}", self.current, self.peeking);
        if index >= self.spaces.len() {
            return;
        }
        if index == self.current {
            self.spaces[index].delivered_unread = false;
            if let Some(id) = tab {
                self.activate(id, window, cx);
            }
            return;
        }
        if self.space_switch.is_some() {
            self.finish_space_switch(true);
        }
        let enter_start = Instant::now();
        let enter_span = gpui_cef::perf::SignpostSpan::begin("enter_space");
        let switch_signpost_id = gpui_cef::perf::signpost_id();
        gpui_cef::perf::signpost_begin(switch_signpost_id, "space_switch");
        self.close_find(window, cx);
        self.close_space_editor(window, cx);
        let direction = if index > self.current { 1. } else { -1. };
        self.spaces[self.current].last_active = self.active;
        self.float_videos_showing(cx);
        self.overview_opening = false;
        let leaving_space_id = self.spaces[self.current].id;
        let leaving_is_agent_controlled = self.spaces[self.current].is_agent_controlled();
        if !leaving_is_agent_controlled {
            self.last_user_space = Some(leaving_space_id);
        }
        let preview_ms = self.capture_active_space_preview(leaving_space_id, false, cx);
        // Never hide an active agent-controlled space's OSR webview when
        // switching away: it has no native NSView to cover the user's space
        // and must keep painting IOSurface frames and running timers.
        if let Some(webview) = self.active_webview() {
            let keep_osr_visible = leaving_is_agent_controlled && !webview.read(cx).is_windowed();
            if !keep_osr_visible {
                webview.read(cx).set_hidden(true);
            }
        }
        for shown_id in self.visible_pane_ids() {
            self.mark_tab_hidden(shown_id);
        }
        self.active = None;
        self.current = index;
        let target_space_id = self.spaces[index].id;
        self.spaces[index].delivered_unread = false;
        self.swipe = None;
        self.swipe_release = None;
        // `last_active` is the later of what the person last showed here and
        // what the agent last worked on; the agent's target alone may be a
        // tab the person has since moved away from.
        let next = tab
            .or(self.space().last_active)
            .or_else(|| {
                self.space()
                    .control
                    .as_ref()
                    .and_then(|control| control.active_tab)
            })
            .filter(|id| self.in_view(*id))
            .or_else(|| self.most_recent_tab_in_view());
        // Starting a page that is asleep or was never opened holds the app up
        // for a few frames, right where the slide moves fastest. Such a page
        // has nothing to show yet anyway, so it waits for the slide to end.
        // App Tabs are native GPUI panes and never create a CEF webview.
        let asleep = next.is_some_and(|id| {
            self.all_tabs()
                .any(|tab| tab.id == id && tab.webview.is_none())
        });
        let target_asleep = next.is_some() && asleep;
        let activate_start = Instant::now();
        let mut activated_sync = false;
        match next {
            Some(id) if asleep => {
                let space = self.space().id;
                cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(SPACE_SWITCH).await;
                    this.update_in(cx, |this, window, cx| {
                        // Unless something else was opened, the space left, or overview opened.
                        if this.active.is_none()
                            && this.space().id == space
                            && !this.spaces_overview
                        {
                            this.activate(id, window, cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Some(id) => {
                self.activate(id, window, cx);
                activated_sync = true;
            }
            None => window.focus(&self.root_focus, cx),
        }
        let activate_ms = activate_start.elapsed().as_secs_f64() * 1000.0;
        self.space_switch = Some(SpaceSwitch {
            start: enter_start,
            from_offset: direction * SPACE_SLIDE_DISTANCE,
            from_space: leaving_space_id,
            to_space: target_space_id,
            target_asleep,
            sync_ms: 0.0,
            preview_ms,
            activate_ms,
            signpost_id: switch_signpost_id,
            pacing: gpui_cef::perf::FramePacingTracker::new(enter_start),
        });
        self.note_shown_space(cx);
        if !activated_sync {
            self.sync_current_takeover_overlay(window, cx);
            cx.notify();
        }
        let sync_ms = enter_start.elapsed().as_secs_f64() * 1000.0;
        if let Some(sw) = self.space_switch.as_mut() {
            sw.sync_ms = sync_ms;
        }
        enter_span.finish(&format!("sync={sync_ms:.1}ms"));
    }

    /// Cmd-Opt-Right and Cmd-Opt-Left. Like Arc, it stops at either end.
    fn step_space(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.current as isize + step;
        if next >= 0 && (next as usize) < self.spaces.len() {
            if self.spaces_overview {
                self.close_spaces_overview(window, cx);
            }
            self.enter_space(next as usize, None, window, cx);
        }
    }

    /// Asks about a new space, in the middle of the window: its name, icon,
    /// color and profile. Nothing is made until that is answered.
    fn new_space(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Not while this window is handling the key or click that asked.
        let takes_keyboard = !crate::launch_in_background();
        cx.defer_in(window, move |this, window, cx| {
            this.open_space_dialog(false, takes_keyboard, window, cx)
        });
    }

    /// Asks before deleting a space, saying what goes with it. The last
    /// persisted space cannot go; an ephemeral task space closes immediately.
    fn confirm_delete_space(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.spaces.get(index) else {
            return;
        };
        if !space.should_persist() {
            let id = space.id;
            self.finish_agent_space(id, agent::Keep::None, true, window, cx);
            return;
        }
        let persisted_count = self.spaces.iter().filter(|s| s.should_persist()).count();
        if persisted_count <= 1 {
            self.show_toast(
                t("无法删除最后一个空间", "The last space can't be deleted"),
                cx,
            );
            return;
        }
        let id = space.id;
        let message = tf(
            || format!("确定要删除“{}”吗？", space.name),
            || format!("Delete “{}”?", space.name),
        );
        let detail = delete_space_confirm_detail(space.tabs.len(), space.favorites.len());
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &message,
            Some(&detail),
            &[t("删除空间", "Delete Space"), t("取消", "Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.delete_space(id, window, cx))
                    .ok();
            }
        })
        .detach();
        cx.notify();
    }

    /// Returns live (non-crashed) webviews for a space's favorites and tabs.
    fn space_live_pages(&self, index: usize) -> Vec<(u64, Entity<Webview>)> {
        self.spaces[index]
            .favorites
            .iter()
            .chain(&self.spaces[index].tabs)
            .filter(|tab| tab.crashed.is_none())
            .filter_map(|tab| Some((tab.id, tab.webview.clone()?)))
            .collect()
    }

    /// Deletes a space and its tabs, which can be reopened like any closed
    /// tab. Deleting the space showing moves to its neighbor first.
    fn delete_space(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_space_after_asking(id, HashSet::new(), window, cx);
    }

    fn delete_space_after_asking(
        &mut self,
        id: u64,
        approved: HashSet<(u64, gpui::EntityId)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.spaces.iter().position(|space| space.id == id) else {
            return;
        };
        if !self.spaces[index].should_persist() {
            self.finish_agent_space(id, agent::Keep::None, true, window, cx);
            return;
        }
        if self.spaces.iter().filter(|s| s.should_persist()).count() <= 1 {
            return;
        }
        let pages = self.space_live_pages(index);
        let keys: Vec<(u64, gpui::EntityId)> = pages
            .iter()
            .map(|(tab_id, webview)| (*tab_id, webview.entity_id()))
            .collect();
        let needed: HashSet<(u64, gpui::EntityId)> =
            unapproved_page_keys(&keys, &approved).into_iter().collect();
        let unapproved: Vec<(u64, Entity<Webview>)> = pages
            .into_iter()
            .filter(|(tab_id, webview)| needed.contains(&(*tab_id, webview.entity_id())))
            .collect();
        if unapproved.is_empty() {
            self.delete_space_now(id, window, cx);
            return;
        }
        let mut next_approved = approved;
        for (tab_id, webview) in &unapproved {
            next_approved.insert((*tab_id, webview.entity_id()));
        }
        match self.ask_batch_pages_to_leave(unapproved, window, cx) {
            leaving::BatchLeave::Immediate => {
                self.delete_space_now(id, window, cx);
            }
            leaving::BatchLeave::Wait(rx) => {
                cx.spawn_in(window, async move |this, cx| {
                    if rx.await == Ok(true) {
                        this.update_in(cx, |this, window, cx| {
                            this.delete_space_after_asking(id, next_approved, window, cx);
                        })
                        .ok();
                    }
                })
                .detach();
            }
            leaving::BatchLeave::Busy => {}
        }
    }

    fn delete_space_now(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.spaces.iter().position(|space| space.id == id) else {
            return;
        };
        if !self.spaces[index].should_persist() {
            self.finish_agent_space(id, agent::Keep::None, true, window, cx);
            return;
        }
        if self.spaces.iter().filter(|s| s.should_persist()).count() <= 1 {
            return;
        }
        if self.spaces[index].control.is_some() {
            self.finish_agent_space(id, agent::Keep::All, true, window, cx);
        }
        let Some(index) = self.spaces.iter().position(|space| space.id == id) else {
            return;
        };
        if index == self.current {
            let neighbor = if index > 0 { index - 1 } else { 1 };
            self.enter_space(neighbor, None, window, cx);
        }
        let mut removed = self.spaces.remove(index);
        self.remove_space_preview(removed.id, cx);
        self.space_adblock.remove(&removed.id);
        self.ntp.remove_space(removed.id);
        if self.current > index {
            self.current -= 1;
        }
        for tab in removed.tabs.drain(..) {
            let url = tab.url(cx);
            let title = tab.title(cx);
            self.push_closed(url, title);
            self.teardown_tab_page(&tab, cx);
            if let Some(old) = tab.favicon {
                drop_image_deferred(old, cx);
            }
        }
        for tab in removed.favorites.drain(..) {
            self.push_closed(tab.url(cx), tab.title(cx));
            self.teardown_tab_page(&tab, cx);
            if let Some(old) = tab.favicon {
                drop_image_deferred(old, cx);
            }
        }
        self.save_spaces(cx);
        self.show_toast(
            tf(
                || format!("已删除 {}", removed.name),
                || format!("Deleted {}", removed.name),
            ),
            cx,
        );
    }

    /// Moves a tab into another space, keeping it pinned or not: at the end
    /// of that space's pins, or at the bottom of its Today. Outside any folder,
    /// and in the other space's profile: it does not ask first, the toast
    /// says when that reloads the page.
    pub(super) fn move_tab_to_space(
        &mut self,
        id: u64,
        target: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A favorite dropped on a space becomes one of its pins.
        if self.unfavorite(id, cx) {
            self.save_spaces(cx);
        }
        let Some((space, _)) = self.find_tab(id) else {
            return;
        };
        if space == target || target >= self.spaces.len() {
            return;
        }
        if self.links.splits.has_tab(id) {
            self.remove_from_split(id, Some(window), cx);
        }
        let Some((space, index)) = self.find_tab(id) else {
            return;
        };
        let mut tab = self.spaces[space].tabs.remove(index);
        if let Some(webview) = tab.webview.as_ref() {
            webview.read(cx).set_hidden(true);
        }
        tab.folder = None;
        let profile = self.spaces[target].profile.clone();
        let reloads = self.change_tab_profile(&mut tab, profile, cx);
        self.spaces[target].insert_tab(tab);
        if self.active == Some(id) {
            self.active = None;
            self.close_find(window, cx);
        }
        // The window follows the tab to its new space, as in Arc.
        self.enter_space(target, Some(id), window, cx);
        self.save_spaces(cx);
        let name = self.spaces[target].name.clone();
        self.show_toast(
            if reloads {
                tf(
                    || format!("已移至 {name}。将在该空间的配置文件中重新加载。"),
                    || format!("Moved to {name}. It reloads in that Space's profile."),
                )
            } else {
                tf(|| format!("已移至 {name}"), || format!("Moved to {name}"))
            },
            cx,
        );
    }

    /// Picks a whole new theme, blending into it without sliding the tabs.
    fn set_space_theme(&mut self, theme: SpaceTheme, cx: &mut Context<Self>) {
        if self.space().theme == theme {
            return;
        }
        if self.space_switch.is_some() {
            self.finish_space_switch(true);
        }
        let now = Instant::now();
        let space_id = self.spaces[self.current].id;
        self.spaces[self.current].theme = theme;
        self.space_switch = Some(SpaceSwitch {
            start: now,
            from_offset: 0.,
            from_space: space_id,
            to_space: space_id,
            target_asleep: false,
            sync_ms: 0.0,
            preview_ms: 0.0,
            activate_ms: 0.0,
            signpost_id: 0,
            pacing: gpui_cef::perf::FramePacingTracker::new(now),
        });
        self.save_spaces(cx);
        cx.notify();
    }

    /// The window's background.
    fn render_backdrop(&self, window: &Window) -> Div {
        space_backdrop(&self.space().theme, window.viewport_size())
    }

    /// How far sideways the space's tabs are drawn: following a swipe,
    /// springing back from one, or sliding in after a switch.
    fn space_offset(&self) -> f32 {
        if let Some(Swipe::Sideways(offset)) = self.swipe {
            return self.rubber_band(offset);
        }
        if let Some(release) = &self.swipe_release {
            if let Some(t) = eased_since(release.start, SPACE_SWITCH) {
                return release.from * (1. - t);
            }
        }
        if let Some(switch) = &self.space_switch {
            if let Some(t) = eased_since(switch.start, SPACE_SWITCH) {
                return switch.from_offset * (1. - t);
            }
        }
        0.
    }

    /// A swipe toward a space that is not there only gives a little.
    fn rubber_band(&self, offset: f32) -> f32 {
        let has_neighbor = if offset < 0. {
            self.current + 1 < self.spaces.len()
        } else {
            self.current > 0
        };
        let offset = if has_neighbor { offset } else { offset * 0.25 };
        offset.clamp(-self.visible_sidebar_width, self.visible_sidebar_width)
    }

    /// A two-finger swipe over the sidebar moves between spaces, the tabs
    /// following the fingers until they lift. Scroll wheels have no touch
    /// phases, so they never start one; and the momentum events that come
    /// after the fingers lift are ignored, as nothing is being swiped then.
    fn on_sidebar_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(px(16.));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        log::debug!(target: "input", "sidebar scroll {:?} {dx:.1},{dy:.1}", event.touch_phase);
        match event.touch_phase {
            TouchPhase::Started => {
                // A swipe whose end was never heard is over all the same.
                if let Some(Swipe::Sideways(offset)) = self.swipe.take() {
                    self.finish_swipe(self.rubber_band(offset), window, cx);
                }
                self.swipe = Some(Swipe::Undecided { x: 0., y: 0. });
            }
            TouchPhase::Moved => match self.swipe {
                Some(Swipe::Undecided { x, y }) => {
                    let (x, y) = (x + dx, y + dy);
                    self.swipe = Some(if x.abs().max(y.abs()) < SWIPE_DECIDE {
                        Swipe::Undecided { x, y }
                    } else if x.abs() > y.abs() {
                        self.swipe_release = None;
                        Swipe::Sideways(x)
                    } else {
                        Swipe::Vertical
                    });
                    cx.notify();
                }
                Some(Swipe::Sideways(offset)) => {
                    self.swipe = Some(Swipe::Sideways(offset + dx));
                    cx.notify();
                }
                _ => {}
            },
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if let Some(Swipe::Sideways(offset)) = self.swipe.take() {
                    self.finish_swipe(self.rubber_band(offset), window, cx);
                }
            }
        }
        if matches!(self.swipe, Some(Swipe::Sideways(_))) {
            cx.stop_propagation();
        }
    }

    /// Fingers swept left go to the next space, right to the previous one;
    /// a short swipe springs back.
    fn finish_swipe(&mut self, offset: f32, window: &mut Window, cx: &mut Context<Self>) {
        let target = if offset <= -SWIPE_THRESHOLD {
            Some(self.current + 1)
        } else if offset >= SWIPE_THRESHOLD {
            self.current.checked_sub(1)
        } else {
            None
        };
        match target.filter(|target| *target < self.spaces.len()) {
            Some(target) => self.enter_space(target, None, window, cx),
            None => {
                self.swipe_release = Some(SidebarSlide {
                    start: Instant::now(),
                    from: offset,
                });
                cx.notify();
            }
        }
    }

    /// Opens the dialog the current space is changed in.
    fn open_space_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Not while this window is handling the key or click that asked.
        cx.defer_in(window, |this, window, cx| {
            this.open_space_dialog(true, true, window, cx)
        });
    }

    /// Puts the dialog away, if it is open: the space it was about is no
    /// longer the one showing.
    fn close_space_editor(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.close_space_dialog(cx);
    }

    // The sidebar's width

    /// The widest the sidebar can be in this window and still leave the page
    /// its minimum width.
    fn sidebar_max_width(window: &Window) -> f32 {
        let window_width = f32::from(window.viewport_size().width);
        // The page keeps `MAIN_ISLAND_INSET` margin from the window's right edge.
        (window_width - PAGE_MIN_WIDTH - SIDEBAR_DIVIDER_GAP - MAIN_ISLAND_INSET)
            .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
    }

    fn finish_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_drag.take().is_some() {
            crate::prefs::set_sidebar_width(self.sidebar_width);
            cx.notify();
        }
    }

    pub(in crate::browser) fn extension_panel_max_width(&self, window: &Window) -> f32 {
        let docked_sidebar = if self.show_sidebar
            && !self.is_top_tabs()
            && !self.is_agent()
            && !window.is_fullscreen()
        {
            self.visible_sidebar_width + SIDEBAR_DIVIDER_GAP
        } else {
            0.0
        };
        extensions::extension_panel_max_width(
            f32::from(window.viewport_size().width),
            docked_sidebar,
        )
    }

    fn finish_extension_panel_resize(&mut self, cx: &mut Context<Self>) {
        if self.extension_panel_drag.take().is_some() {
            crate::prefs::set_extension_panel_width(self.extension_panel_width);
            cx.notify();
        }
    }

    pub(in crate::browser) fn set_extension_panel_collapsed(
        &mut self,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.extension_panel_collapsed == collapsed {
            return;
        }
        self.extension_panel_collapsed = collapsed;
        if collapsed {
            self.extension_panel_drag = None;
        }
        cx.notify();
    }

    /// Resize handle along the sidebar's right border.
    ///
    /// Docked, it straddles `W` inside GPUI-owned space (`[W -
    /// SIDEBAR_RESIZE_INSIDE, W + SIDEBAR_DIVIDER_GAP]`). Floating, it stays
    /// strictly inside `card` (`[card.right() - SIDEBAR_RESIZE_INSIDE,
    /// card.right()]`) and spans `card.origin.y .. card.origin.y +
    /// card.size.height` so native CEF never swallows hover or drag.
    /// Double-click resets the width.
    fn render_sidebar_resize_handle(
        &self,
        card: Bounds<Pixels>,
        floating: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let card_left = f32::from(card.origin.x);
        let (left, width) =
            sidebar_resize_hit_span(card_left, self.visible_sidebar_width, floating);
        let dragging = self.sidebar_drag.is_some();
        let pill_left = SIDEBAR_RESIZE_INSIDE + (SIDEBAR_DIVIDER_GAP - 3.) / 2.;
        div()
            .id("sidebar-resize")
            .group("sidebar-resize-handle")
            .absolute()
            .top(card.origin.y)
            .h(card.size.height)
            .left(px(left))
            .w(px(width))
            .occlude()
            .cursor(CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.peek_task = None;
                    if event.click_count == 2 {
                        this.sidebar_drag = None;
                        this.sidebar_width = SIDEBAR_WIDTH;
                        crate::prefs::set_sidebar_width(SIDEBAR_WIDTH);
                    } else {
                        this.sidebar_drag =
                            Some(f32::from(event.position.x) - this.visible_sidebar_width);
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .absolute()
                            .when(!floating, |pill| pill.left(px(pill_left)))
                            .when(floating, |pill| pill.right(px(2.)))
                            .w(px(3.))
                            .h(px(36.))
                            .rounded_full()
                            .bg(rgba(ring_active()))
                            .opacity(if dragging { 1. } else { 0. })
                            .group_hover("sidebar-resize-handle", |pill| pill.opacity(1.)),
                    ),
            )
    }

    // The command bar

    /// Cmd-T opens the command bar empty, for a new tab. Cmd-L, or a click on
    /// the address, opens it on the current URL, selected so typing replaces
    /// it.
    fn open_command_bar(&mut self, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command_bar(cx);
        let text = if new_tab {
            String::new()
        } else {
            let url = self.active_tab().map(|tab| tab.url(cx)).unwrap_or_default();
            if is_new_tab_url(&url) {
                String::new()
            } else {
                crate::extensions::display_url(&url)
            }
        };
        // Most recently used first, then the rest in sidebar order.
        // Tabs in every space: picking one in another space switches to it.
        let mut remaining: HashMap<_, _> = self.all_tabs().map(|tab| (tab.id, tab)).collect();
        let mut ordered = Vec::with_capacity(remaining.len());
        ordered.extend(self.recent.iter().filter_map(|id| remaining.remove(id)));
        ordered.extend(
            self.all_tabs()
                .filter(|tab| remaining.contains_key(&tab.id)),
        );
        let tabs = ordered
            .into_iter()
            .map(|tab| TabEntry {
                id: tab.id,
                title: tab.label(cx),
                page_title: tab.title(cx),
                url: crate::extensions::display_url(&tab.url(cx)),
                icon: tab.icon,
                favicon: tab.favicon.clone(),
            })
            .collect();
        // Cmd-L or clicking the top toolbar address pill opens the command bar
        // directly in place over that pill, using its actual laid-out bounds.
        // Cmd-T / new-tab opens centered.
        let bounds = self.address_bar_bounds.get();
        let anchor = (!new_tab && bounds.size.width > px(0.)).then(|| {
            (
                gpui::point(bounds.origin.x, (bounds.origin.y - px(1.)).max(px(0.))),
                f32::from(bounds.size.width),
            )
        });
        // History is the profile's, so the bar completes from this space's.
        let profile = profile_key(self.space().profile.as_deref());
        let theme = self.space().theme.clone();
        let private = self.is_private();
        let bar =
            cx.new(|cx| CommandBar::new(text, new_tab, anchor, tabs, profile, private, theme, cx));

        let opened = crate::ui::open_popup_overlay(window, cx, true, &bar, |bar, window, cx| {
            bar.attach(window, cx)
        });
        match opened {
            Ok(handle) => {
                let subscription = cx.subscribe_in(&bar, window, Self::on_command_bar_event);
                self.command_bar = Some((handle, subscription));
                // Once the bar has shown over the field it came out of, the
                // field goes, until the bar is on its way back.
                if anchor.is_some() {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                        this.update(cx, |this, cx| {
                            let same = this
                                .command_bar
                                .as_ref()
                                .is_some_and(|(open, _)| *open == handle);
                            if same {
                                this.address_hidden = true;
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .detach();
                }
            }
            Err(error) => log::error!("could not open the command bar: {error}"),
        }
    }

    /// Closes the command bar's window there and then, and that of one
    /// still on its way out.
    fn close_command_bar(&mut self, cx: &mut Context<Self>) {
        self.address_hidden = false;
        let bars = [self.command_bar.take(), self.leaving_command_bar.take()];
        for (handle, _) in bars.into_iter().flatten() {
            close_overlay(handle.into(), cx);
        }
    }

    fn on_command_bar_event(
        &mut self,
        _: &Entity<CommandBar>,
        event: &CommandBarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, CommandBarEvent::Closed) {
            // The bar has gone back into the address, and closes its window
            // itself. One opened since is another bar, and stays.
            self.leaving_command_bar = None;
            return;
        }
        // The browser goes on at once, with the keyboard, while the bar
        // finishes going away over it.
        if let Some((handle, _)) = self.leaving_command_bar.take() {
            close_overlay(handle.into(), cx);
        }
        self.leaving_command_bar = self.command_bar.take();
        self.address_hidden = false;
        window.activate_window();
        match event {
            CommandBarEvent::Open { url, new_tab } => {
                match (own_page(url), new_tab, self.active_webview()) {
                    (Some(name), _, _) => self.open_own_page(name, window, cx),
                    (None, false, Some(webview)) => {
                        self.clear_active_crash(cx);
                        webview.read(cx).load_url(url);
                        self.focus_page(window, cx);
                    }
                    (None, false, None) => {
                        if !self.navigate_active_new_tab(url.clone(), window, cx) {
                            self.open_tab(url.clone(), window, cx);
                        }
                    }
                    _ => self.open_tab(url.clone(), window, cx),
                }
            }
            CommandBarEvent::SwitchToTab(id) => self.activate(*id, window, cx),
            CommandBarEvent::CopyAnswer(answer) => {
                cx.write_to_clipboard(ClipboardItem::new_string(answer.clone()));
                self.show_toast(
                    tf(|| format!("已复制 {answer}"), || format!("Copied {answer}")),
                    cx,
                );
                self.focus_page(window, cx);
            }
            CommandBarEvent::Run(action) => {
                self.focus_page(window, cx);
                window.dispatch_action(action.boxed_clone(), cx);
            }
            CommandBarEvent::RunSkill(name) => {
                self.run_local_skill(name.clone(), window, cx);
            }
            CommandBarEvent::Dismissed => self.focus_page(window, cx),
            CommandBarEvent::Closed => {}
        }
        cx.notify();
    }

    fn focus_page(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_webview() {
            Some(webview) => window.focus(&webview.focus_handle(cx), cx),
            None => window.focus(&self.root_focus, cx),
        }
    }

    fn run_local_skill(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_page(window, cx);
        self.show_toast(
            tf(
                || format!("正在运行技能“{name}”…"),
                || format!("Running skill '{name}'…"),
            ),
            cx,
        );
        cx.spawn(async move |this, cx| {
            let skill_name = name.clone();
            let output = cx
                .background_executor()
                .spawn(async move {
                    let bin = std::env::current_exe()
                        .ok()
                        .and_then(|p| p.parent().map(|dir| dir.join("sedna")))
                        .filter(|p| p.is_file())
                        .unwrap_or_else(|| std::path::PathBuf::from("sedna"));
                    std::process::Command::new(bin)
                        .args(["skill", "run", &skill_name, "--json"])
                        .output()
                })
                .await;

            let message = match output {
                Ok(out) if out.status.success() => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&stdout) {
                        if let Some(ms) = val.get("duration_ms").and_then(|v| v.as_u64()) {
                            tf(
                                || format!("技能“{name}”已完成（{ms}ms）"),
                                || format!("Skill '{name}' finished ({ms}ms)"),
                            )
                        } else {
                            tf(
                                || format!("技能“{name}”已完成"),
                                || format!("Skill '{name}' finished"),
                            )
                        }
                    } else {
                        tf(
                            || format!("技能“{name}”已完成"),
                            || format!("Skill '{name}' finished"),
                        )
                    }
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    if stderr.is_empty() {
                        tf(
                            || format!("技能“{name}”失败（退出码 {}）", out.status),
                            || format!("Skill '{name}' failed (exit {})", out.status),
                        )
                    } else {
                        let first_line = stderr.lines().next().unwrap_or(&stderr);
                        tf(
                            || format!("技能“{name}”失败：{first_line}"),
                            || format!("Skill '{name}' failed: {first_line}"),
                        )
                    }
                }
                Err(err) => tf(
                    || format!("无法运行技能“{name}”：{err}"),
                    || format!("Could not run skill '{name}': {err}"),
                ),
            };
            this.update(cx, |this, cx| {
                this.show_toast(message, cx);
            })
            .ok();
        })
        .detach();
    }

    // Find in page

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_webview().is_none() {
            return;
        }
        match self.find.as_ref() {
            // Cmd-F again selects the query, ready to be replaced.
            Some(find) => find.input.update(cx, |input, cx| {
                let text = input.text().to_string();
                input.set_text(text, true, cx);
            }),
            None => {
                let placeholder = t("在页面中查找", "Find in page");
                let input = browser_field(placeholder, String::new(), false, &self.find_focus, cx);
                cx.subscribe(&input, |this, _, _: &text_input::Changed, cx| {
                    this.find_typed(cx)
                })
                .detach();
                self.find = Some(FindBar {
                    input,
                    searched: String::new(),
                });
            }
        }
        window.focus(&self.find_focus, cx);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_none() {
            return;
        }
        if let Some(webview) = self.active_webview() {
            webview.read(cx).stop_finding();
        }
        if self.find_focus.is_focused(window) {
            self.focus_page(window, cx);
        }
        cx.notify();
    }

    /// Searches the page for what the find field holds. Not while an input
    /// method is composing: the pinyin is not the query yet.
    fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(webview) = self.active_webview() else {
            return;
        };
        let Some(find) = self.find.as_mut() else {
            return;
        };
        let Some(query) = find.input.read(cx).committed_text().map(str::to_string) else {
            return;
        };
        webview.read(cx).find(&query, forward);
        find.searched = query;
    }

    /// The find field's text changed: search as it is typed.
    fn find_typed(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_ref() else {
            return;
        };
        if needs_search(find.input.read(cx).committed_text(), &find.searched) {
            self.find_step(true, cx);
        }
        cx.notify();
    }

    fn on_find_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match FieldKey::of(&event.keystroke) {
            Some(FieldKey::Submit { reverse }) => self.find_step(!reverse, cx),
            Some(FieldKey::Cancel) => self.close_find(window, cx),
            None => {}
        }
    }

    // Clipboard and editing

    /// Whether one of the browser's own fields has the keyboard.
    fn in_a_field(&self, window: &Window) -> bool {
        self.find_focus.is_focused(window)
            || self.sidebar_filter_focus.is_focused(window)
            || self.folder_edit_focus.is_focused(window)
            || self.tab_edit_focus.is_focused(window)
            || self.ntp.has_focused_field(window)
    }

    /// Copy, paste and friends go to the page. In the browser's own fields
    /// the field takes them itself; what reaches here (undo) does nothing.
    fn edit(&mut self, command: EditCommand, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_a_field(window) {
            return;
        }
        if let Some(webview) = self.active_webview() {
            webview.read(cx).edit(command);
        }
    }

    fn copy_url(&mut self, markdown: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        // Only the copy loses its trackers; the page keeps its address.
        let url = crate::url::strip_tracking(&tab.url(cx));
        let text = if markdown {
            // Brackets in a title would end the link text early.
            let title = tab.title(cx).replace('[', "(").replace(']', ")");
            format!("[{title}]({url})")
        } else {
            url
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_toast(
            if markdown {
                t("已复制为 Markdown", "Copied as Markdown")
            } else {
                t("已复制网址", "Copied URL")
            },
            cx,
        );
    }

    fn copy_page_as_markdown(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let tab_title = tab.title(cx);
        let tab_url = tab.url(cx);
        let Some(webview) = tab.webview.clone() else {
            self.show_toast(t("请先打开网页", "Open a web page first"), cx);
            return;
        };
        let (target_id, ffi, wv_url) = {
            let wv = webview.read(cx);
            (wv.target_id(), wv.devtools_ffi(), wv.url())
        };
        let Some(target_id) = target_id else {
            self.show_toast(t("页面尚未就绪", "Page is not ready yet"), cx);
            return;
        };
        let effective_url = if wv_url.is_empty() { tab_url } else { wv_url };
        let expr = crate::markdown::build_extract_expression(true);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let page = crate::agent::page::Page::attach_with_ffi(&target_id, ffi)
                        .map_err(|_| ())?;
                    page.eval(&expr, Duration::from_secs(5)).map_err(|_| ())
                })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(payload) => {
                    let md = crate::markdown::extract_payload_to_markdown(
                        &payload,
                        &tab_title,
                        &effective_url,
                        true,
                    );
                    let bytes = md.len();
                    cx.write_to_clipboard(ClipboardItem::new_string(md));
                    let msg = if bytes < 1024 {
                        tf(
                            || format!("已复制 Markdown（{bytes} B）"),
                            || format!("Copied Markdown ({bytes} B)"),
                        )
                    } else {
                        tf(
                            || format!("已复制 Markdown（{:.1} KB）", bytes as f64 / 1024.0),
                            || format!("Copied Markdown ({:.1} KB)", bytes as f64 / 1024.0),
                        )
                    };
                    this.show_toast(msg, cx);
                }
                Err(()) => this.show_toast(
                    t(
                        "无法将页面复制为 Markdown",
                        "Could not copy page as Markdown",
                    ),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn toggle_pin_context_for_agent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let tab_id = tab.id;
        self.toggle_pin_context_for_tab(tab_id, window, cx);
    }

    fn toggle_pin_context_for_tab(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((title, url, space_id)) = self.spaces.iter().find_map(|space| {
            space
                .favorites
                .iter()
                .chain(space.tabs.iter())
                .find(|tab| tab.id == tab_id)
                .map(|tab| (tab.title(cx), tab.url(cx), space.id))
        }) else {
            return;
        };
        let Some(win_handle) = window.window_handle().downcast::<BrowserWindow>() else {
            return;
        };
        let pinned =
            crate::agent::pinned_context::toggle_pin(tab_id, win_handle, space_id, title, url, cx);
        self.show_toast(
            if pinned {
                t("已为 Agent 固定（MCP）", "Pinned for Agents (MCP)")
            } else {
                t("已取消为 Agent 固定（MCP）", "Unpinned from Agents (MCP)")
            },
            cx,
        );
        cx.notify();
    }

    fn render_pinned_context_indicator(tab: &Tab, cx: &App) -> Option<AnyElement> {
        crate::agent::pinned_context::is_pinned(tab.id, cx).then(|| {
            div()
                .flex_shrink_0()
                .px(px(5.))
                .py(px(1.))
                .rounded_full()
                .bg(rgba(colors().glass_active))
                .text_xs()
                .text_color(rgba(colors().text_dim))
                .child("MCP")
                .into_any_element()
        })
    }

    /// Opens the clipboard's text in this tab: as an address if it is one,
    /// otherwise as a search, the way the command bar does on Enter.
    fn paste_and_go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let engine = crate::settings::current().engine();
        let Some(mut url) = crate::url::normalize_url(&text, &engine) else {
            return;
        };
        // Any page can put text on the clipboard, and a javascript: address
        // would run in whatever site this tab shows, so it is searched for.
        if crate::url::is_script_url(&url) {
            url = engine.url(text.trim());
        }
        match (own_page(&url), self.active_webview()) {
            (Some(name), _) => self.open_own_page(name, window, cx),
            (None, Some(webview)) => {
                self.clear_active_crash(cx);
                webview.read(cx).load_url(&url);
                self.focus_page(window, cx);
            }
            (None, None) => self.open_tab(url, window, cx),
        }
        cx.notify();
    }

    fn show_toast(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        // The only trace of a toast outside the window, for the smoke test.
        log::debug!("toast: {text}");
        self.toast = Some(text);
        self.toast_generation += 1;
        let generation = self.toast_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            this.update(cx, |this, cx| {
                if this.toast_generation == generation {
                    this.toast = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn with_page(&self, cx: &mut Context<Self>, f: impl FnOnce(&Webview)) {
        if let Some(webview) = self.active_webview() {
            f(webview.read(cx));
        }
    }

    /// Like `with_page`, for moving the page somewhere: a crashed page comes
    /// back to life doing that.
    fn navigate_page(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&Webview)) {
        self.clear_active_crash(cx);
        self.with_page(cx, f);
    }

    // Rendering

    /// A round, borderless icon button that turns to glass under the pointer.
    /// When `enabled` is false it is dimmed and clicking does nothing.
    fn icon_button(
        &self,
        id: impl Into<ElementId>,
        icon_name: &'static str,
        enabled: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let button = self.bare_icon_button(id, icon_name, enabled, cx, on_click);
        if enabled {
            button
                .hover(|style| style.bg(rgba(colors().glass_hover)))
                .active(|style| style.bg(rgba(colors().glass_active)))
        } else {
            button
        }
    }

    /// An icon button with no glass under the pointer: what [`Self::icon_button`]
    /// is made from.
    fn bare_icon_button(
        &self,
        id: impl Into<ElementId>,
        icon_name: &'static str,
        enabled: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let base = div()
            .id(id.into())
            .role(Role::Button)
            .focus_visible(|s| s.shadow(crate::style::focus_ring()))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            // Inside a drag handle, a press on a button must not move the window.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icon(
                icon_name,
                if enabled {
                    rgba(colors().text_dim)
                } else {
                    rgba(colors().text_faint)
                },
            ));

        if enabled {
            base.cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_click(this, window, cx)
                }))
        } else {
            base
        }
    }

    /// A button on a tab's row: close, unload, remove. The row is already
    /// lit under the pointer, so the button lights a small tile of its own,
    /// brighter than the row, and its icon with it: which of the row's
    /// buttons a press would land on, and that it is not the tab itself.
    fn tab_button(
        &self,
        id: impl Into<ElementId>,
        icon_name: &'static str,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        const GROUP: &str = "tab-button";
        let symbol = gpui::svg()
            .path(SharedString::from(format!("icons/{icon_name}.svg")))
            .size(px(16.))
            .flex_shrink_0()
            .text_color(rgba(colors().text_dim))
            .group_hover(GROUP, |style| style.text_color(rgba(colors().text)));
        div()
            .id(id.into())
            .role(Role::Button)
            .group(GROUP)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .cursor_pointer()
            // A press on a button must not start dragging the tab.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_click(this, window, cx)
            }))
            .child(
                div()
                    .id("tile")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded(px(6.))
                    .group_hover(GROUP, |style| style.bg(rgba(colors().glass_active)))
                    .group_active(GROUP, |style| style.bg(rgba(colors().glass_hover)))
                    .child(symbol),
            )
    }

    fn render_sidebar_toggle(&self, id: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        self.icon_button(
            id,
            if self.show_sidebar {
                "layout-sidebar-left-collapse"
            } else {
                "layout-sidebar-left-expand"
            },
            true,
            cx,
            |this, _, cx| this.toggle_sidebar(cx),
        )
        .labelled(if self.show_sidebar {
            t("隐藏边栏", "Hide Sidebar")
        } else {
            t("显示边栏", "Show Sidebar")
        })
    }

    /// Back, forward, and reload/stop.
    fn render_nav_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_go_back, can_go_forward, has_page) = match self.active_webview() {
            Some(webview) => {
                let webview = webview.read(cx);
                (webview.can_go_back(), webview.can_go_forward(), true)
            }
            None => (false, false, false),
        };

        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                self.icon_button("back", "arrow-left", can_go_back, cx, |this, _, cx| {
                    this.navigate_page(cx, |page| page.go_back())
                })
                .labelled(t("后退", "Back")),
            )
            .child(
                self.icon_button(
                    "forward",
                    "arrow-right",
                    can_go_forward,
                    cx,
                    |this, _, cx| this.navigate_page(cx, |page| page.go_forward()),
                )
                .labelled(t("前进", "Forward")),
            )
            .child(self.render_reload_button(has_page, cx))
    }

    /// Reload, as Arc has it: an arrow going round, which a press turns a
    /// little way to the right and lets fall back. Pressed while the page
    /// loads, it stops the load.
    fn render_reload_button(&self, has_page: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let color = if has_page {
            colors().text_dim
        } else {
            colors().text_faint
        };
        // While the page loads a press stops it, so the button says so: an x
        // and "Stop", where the arrow would promise a reload it won't do.
        let loading = has_page
            && self
                .active_webview()
                .is_some_and(|page| page.read(cx).is_loading());
        let arrow = gpui::svg()
            .path(if loading {
                "icons/x.svg"
            } else {
                "icons/arrow-clockwise.svg"
            })
            .size(px(16.))
            .flex_shrink_0()
            .text_color(rgba(color));
        let nudged = self
            .reload_pressed
            .filter(|(at, _)| !loading && at.elapsed() < RELOAD_NUDGE);
        let arrow = match nudged {
            // Each press its own, so one straight after another starts over.
            Some((_, press)) => arrow
                .with_animation(
                    ElementId::NamedInteger("reload-nudge".into(), press),
                    Animation::new(RELOAD_NUDGE),
                    |arrow, along| {
                        let turn = gpui::percentage(RELOAD_NUDGE_TURN * nudge(along));
                        arrow.with_transformation(gpui::Transformation::rotate(turn))
                    },
                )
                .into_any_element(),
            None => arrow.into_any_element(),
        };
        let button = div()
            .id("reload")
            .role(Role::Button)
            .labelled(if loading {
                t("停止", "Stop")
            } else {
                t("重新加载", "Reload")
            })
            .focus_visible(|s| s.shadow(crate::style::focus_ring()))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            // Inside a drag handle, a press on a button must not move the window.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(arrow);
        if !has_page {
            return button;
        }
        button
            .cursor_pointer()
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .active(|style| style.bg(rgba(colors().glass_active)))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.navigate_page(cx, |page| {
                    if page.is_loading() {
                        page.stop();
                    } else {
                        page.reload();
                    }
                });
                // Drawn again when the nudge is over, to come to rest.
                let press = this.reload_pressed.map_or(0, |(_, press)| press + 1);
                this.reload_pressed = Some((Instant::now(), press));
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(RELOAD_NUDGE).await;
                    this.update(cx, |_, cx| cx.notify()).ok();
                })
                .detach();
            }))
    }

    /// The strip at the top of the sidebar. It drags the window.
    ///
    /// Windowed, it leaves room for the traffic lights, puts the sidebar toggle
    /// on the left, and the inline filter toggle on the right. Navigation
    /// controls live in the top toolbar.
    fn render_titlebar(&self, layout: SidebarLayout, cx: &mut Context<Self>) -> impl IntoElement {
        let filter_active = self.sidebar_filter_input.is_some() || !self.sidebar_filter.is_empty();
        let filter_toggle = div()
            .id("sidebar-filter-toggle")
            .role(Role::Button)
            .aria_label(t("筛选标签页与历史记录", "Filter tabs & history"))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(filter_active, |btn| btn.bg(rgba(pill_active_bg())))
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .active(|style| style.bg(rgba(colors().glass_active)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                if this.sidebar_filter_input.is_some() {
                    this.close_sidebar_filter(window, cx);
                } else {
                    this.open_sidebar_filter(window, cx);
                }
            }))
            .child(icon(
                "search",
                rgba(if filter_active {
                    colors().text
                } else {
                    colors().text_dim
                }),
            ));

        let strip = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .h(px(TITLEBAR_HEIGHT))
            .on_mouse_down(MouseButton::Left, window_drag_handle);
        match layout {
            SidebarLayout::Fullscreen => strip
                .child(self.render_sidebar_toggle("sidebar", cx))
                .child(div().flex_1())
                .child(filter_toggle),
            SidebarLayout::Window => strip
                .pl(px(sidebar_toggle_left(false) - SIDEBAR_PAD_X))
                .child(self.render_sidebar_toggle("sidebar", cx))
                .child(div().flex_1())
                .child(filter_toggle),
        }
    }

    pub(super) fn apply_tab_bar_layout_change(&mut self, cx: &mut Context<Self>) {
        clear_sidebar_transient_for_layout(
            crate::settings::current().tab_bar_layout,
            &mut self.peeking,
            &mut self.peek_task,
            &mut self.sidebar_drag,
        );
        cx.notify();
    }

    fn open_sidebar_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = t("筛选标签页与历史记录...", "Filter tabs & history...");
        let input = browser_field(
            placeholder,
            String::new(),
            false,
            &self.sidebar_filter_focus,
            cx,
        );
        cx.subscribe(&input, |this, input, _: &text_input::Changed, cx| {
            // Pinyin being composed leaves the filter as it was.
            if let Some(query) = input.read(cx).committed_text() {
                this.sidebar_filter = query.to_string();
            }
            cx.notify();
        })
        .detach();
        self.sidebar_filter_input = Some(input);
        window.focus(&self.sidebar_filter_focus, cx);
        cx.notify();
    }

    fn close_sidebar_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_filter_input = None;
        self.sidebar_filter.clear();
        window.focus(&self.root_focus, cx);
        cx.notify();
    }

    fn render_sidebar_filter_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let input = self.sidebar_filter_input.clone()?;
        let has_text = !input.read(cx).text().is_empty();
        Some(
            div()
                .id("sidebar-filter-bar")
                .role(Role::Group)
                .aria_label(t("筛选标签页和历史记录", "Filter tabs and history"))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if let Some(FieldKey::Cancel) = FieldKey::of(&event.keystroke) {
                        cx.stop_propagation();
                        this.close_sidebar_filter(window, cx);
                    }
                }))
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .h(px(30.))
                .pl(px(10.))
                .pr(px(4.))
                .mb(px(4.))
                .rounded_full()
                .bg(rgba(colors().glass))
                .border_1()
                .border_color(rgba(colors().stroke))
                .text_xs()
                .child(icon("search", rgba(colors().text_faint)))
                .child(input.clone())
                .child(
                    div()
                        .id("sidebar-filter-clear")
                        .role(Role::Button)
                        .aria_label(t("关闭筛选", "Close filter"))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded_full()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(colors().glass_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            if has_text {
                                input.update(cx, |input, cx| input.set_text("", false, cx));
                            } else {
                                this.close_sidebar_filter(window, cx);
                            }
                        }))
                        .child(icon("x", rgba(colors().text_dim))),
                )
                .into_any_element(),
        )
    }

    /// The address pill in the top toolbar: clean full-width pill showing the
    /// active host or prompt. Clicking it opens the command bar on the URL.
    fn render_address_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let raw_url = self.active_tab().map(|tab| tab.url(cx)).unwrap_or_default();
        let url = if is_new_tab_url(&raw_url) {
            String::new()
        } else {
            crate::extensions::display_url(&raw_url)
        };
        let empty = url.is_empty();
        let address_bounds = self.address_bar_bounds.clone();
        let locate = canvas(
            move |bounds, _, _| address_bounds.set(bounds),
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        div()
            .id("address")
            .relative()
            .role(Role::Button)
            .aria_label(if empty {
                SharedString::from(t("搜索或输入网址", "Search or enter address"))
            } else {
                SharedString::from(tf(|| format!("网址：{url}"), || format!("Address: {url}")))
            })
            .group(ADDRESS_GROUP)
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .pl(px(12.))
            .pr(px(8.))
            .rounded_full()
            .bg(rgba(colors().glass))
            .border_1()
            .border_color(rgba(colors().stroke))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.open_command_bar(false, window, cx)))
            .when(self.address_hidden, |pill| pill.opacity(0.))
            .child(locate)
            .when(empty, |pill| {
                pill.child(icon("search", rgba(colors().text_faint)))
            })
            .child(div().flex_1().min_w_0().child(Self::render_url(&url)))
            .children(self.render_webmcp_badge(cx))
            .children(self.render_site_info_button(cx).filter(|_| !empty))
    }

    /// Passive `"Agent-Ready"` pill shown in the address bar when the active tab
    /// exposes WebMCP tools.
    fn render_webmcp_badge(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let tab_id = self.active_tab().map(|tab| tab.id)?;
        let tools = self.webmcp_tools.get(&tab_id).filter(|t| !t.is_empty())?;
        let count = tools.len();
        let label = if count == 1 {
            t("Agent 就绪 · 1 个工具", "Agent-Ready · 1 tool").to_string()
        } else {
            tf(
                || format!("Agent 就绪 · {count} 个工具"),
                || format!("Agent-Ready · {count} tools"),
            )
        };
        let summary = tf(
            || format!("WebMCP 工具：{}", tools.join(", ")),
            || format!("WebMCP tools: {}", tools.join(", ")),
        );
        Some(
            div()
                .id("webmcp-badge")
                .role(Role::Button)
                .aria_label(SharedString::from(label.clone()))
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(4.))
                .h(px(22.))
                .px(px(8.))
                .rounded_full()
                .bg(rgba(pill_active_bg()))
                .border_1()
                .border_color(rgba(colors().stroke))
                .text_xs()
                .text_color(rgba(colors().text_dim))
                .cursor_pointer()
                .hover(|style| style.bg(rgba(colors().glass_hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.show_toast(summary.clone(), cx);
                }))
                .child(icon("code", rgba(colors().text_dim)))
                .child(SharedString::from(label)),
        )
    }

    fn toolbar_button(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        open: bool,
    ) -> Stateful<Div> {
        div()
            .id(id.into())
            .role(Role::Button)
            .labelled(label)
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(TOOLBAR_BUTTON_SIZE))
            .rounded(px(9.))
            .cursor_pointer()
            .when(open, |btn| btn.bg(rgba(pill_active_bg())))
            .when(!open, |btn| btn.hover(|s| s.bg(rgba(colors().glass_hover))))
            .active(|s| s.bg(rgba(colors().glass_active)))
            .focus_visible(|s| s.shadow(focus_ring()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    /// Full-width navigation, address bar and toolbar actions.
    fn render_top_toolbar(
        &self,
        fullscreen: bool,
        top_tabs: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let show_collapsed_toggle = !self.show_sidebar && !top_tabs;

        let agent_indicator = self.toolbar_agent_indicator();
        let spaces_overview_button = Self::toolbar_button(
            "spaces-overview-button",
            agent_indicator.label(),
            self.overview_opening,
        )
        .on_click(cx.listener(|this, _, window, cx| {
            cx.stop_propagation();
            this.toggle_spaces_overview(window, cx);
        }))
        .child(agent_indicator.icon());

        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .w_full()
            .h(px(TITLEBAR_HEIGHT))
            .px(px(MAIN_ISLAND_TOOLBAR_PAD_X))
            .when(show_collapsed_toggle, |bar| {
                bar.pl(px(if fullscreen {
                    MAIN_ISLAND_TOOLBAR_PAD_X
                } else {
                    TRAFFIC_LIGHTS_WIDTH
                }))
            })
            .gap(px(8.))
            .bg(rgba(island_surface_bg()))
            .border_b_1()
            .border_color(rgba(main_island_border()))
            .on_mouse_down(MouseButton::Left, window_drag_handle)
            .when(show_collapsed_toggle, |bar| {
                bar.child(self.render_sidebar_toggle("toolbar-sidebar-toggle", cx))
            })
            .child(self.render_nav_buttons(cx))
            .child(self.render_address_bar(cx))
            .child({
                let right = div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(TOOLBAR_BUTTON_GAP))
                    .child(self.render_extensions_button(cx))
                    .child(spaces_overview_button)
                    .child(self.render_hub_button(cx));
                #[cfg(not(target_os = "macos"))]
                let right = right.child(self.render_window_controls(cx));
                right
            })
    }

    #[cfg(not(target_os = "macos"))]
    fn render_window_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let btn = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .size(px(28.))
                .rounded(px(6.))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };

        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .pl(px(4.))
            .child(
                btn("window-minimize", t("最小化", "Minimize"))
                    .hover(|style| style.bg(rgba(colors().glass_hover)))
                    .on_click(cx.listener(|_, _, window, _| window.minimize_window()))
                    .child(icon("minus", rgba(colors().text_dim))),
            )
            .child(
                btn("window-maximize", t("最大化", "Maximize"))
                    .hover(|style| style.bg(rgba(colors().glass_hover)))
                    .on_click(cx.listener(|_, _, window, _| window.zoom_window()))
                    .child(
                        div()
                            .size(px(9.))
                            .border_1()
                            .border_color(rgba(colors().text_dim))
                            .rounded(px(1.5)),
                    ),
            )
            .child(
                btn("window-close", t("关闭", "Close"))
                    .hover(|style| style.bg(rgba(0xe81123cc)))
                    .on_click(cx.listener(|_, _, window, cx| crate::close_window(window, cx)))
                    .child(icon("x", rgba(colors().text_dim))),
            )
    }

    /// What a tab shows in place of its icon while its page loads: an arc
    /// that turns.
    fn render_loading_mark(id: u64, color: gpui::Hsla) -> AnyElement {
        gpui::svg()
            .path("icons/loader.svg")
            .size(px(16.))
            .flex_shrink_0()
            .text_color(color)
            .with_animation(
                ElementId::NamedInteger("tab-loading".into(), id),
                Animation::new(Duration::from_millis(850))
                    .repeat()
                    .with_max_fps(MOTION_FPS),
                |arc, turned| {
                    arc.with_transformation(gpui::Transformation::rotate(gpui::percentage(turned)))
                },
            )
            .into_any_element()
    }

    /// The page's favicon, or the tab's Tabler icon until one has loaded.
    fn render_tab_icon(tab: &Tab, color: gpui::Hsla) -> AnyElement {
        match tab.favicon.as_ref() {
            Some(favicon) => gpui::img(ImageSource::Render(favicon.clone()))
                .size(px(16.))
                .flex_shrink_0()
                .rounded(px(3.))
                .into_any_element(),
            None => icon(tab.icon, color).into_any_element(),
        }
    }

    /// A tab in the sidebar. The active one is raised into a glass pane. On
    /// hover a Today tab offers to close, and a pinned tab to unload, while
    /// it is loaded, and to go away.
    fn render_tab_row(&self, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        // Two tabs that show together share a row, a half each.
        let partner = self
            .row_partner(tab.id)
            .and_then(|partner| self.all_tabs().find(|other| other.id == partner));
        match partner {
            Some(partner) => self.render_split_row(tab, partner, cx),
            // With another tab held over it, the row shows the split to be.
            None if self.split_target() == Some(tab.id) => self.render_split_preview_row(tab, cx),
            None => self.render_lone_tab_row(tab, cx).into_any_element(),
        }
    }

    fn render_lone_tab_row(&self, tab: &Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let id = tab.id;
        let selected = self.shows_tab(id);
        let loaded = tab.webview.is_some();
        let group = SharedString::from(format!("tab-{id}"));
        let label_color = if selected {
            rgba(colors().text)
        } else if loaded || !tab.pinned {
            rgba(colors().text_dim)
        } else {
            // A pinned tab that is not loaded yet.
            rgba(colors().text_faint)
        };

        let row = if selected {
            div().bg(rgba(pill_active_bg()))
        } else {
            div()
        };
        let dragged = DraggedTab {
            id,
            title: SharedString::from(tab.label(cx)),
            icon: tab.icon,
            favicon: tab.favicon.clone(),
            ground: self.space().theme.tint().0,
            joining: self.tab_joining(),
        };
        let can_split = !selected && self.active.is_some();
        let row = Self::tab_drop_zone(row, DropSlot::Tab(id), cx);
        row.id(ElementId::NamedInteger("tab".into(), id))
            .role(Role::Tab)
            .aria_label(self.tab_accessible_label(tab, cx))
            .aria_selected(selected)
            .on_drag(dragged, {
                // Where in it the pointer has hold of it: what a drag's
                // moves carry is this value, not the view made here.
                let held = self.tab_grab();
                move |dragged, grab, _, cx| {
                    held.set(grab);
                    cx.new(|_| dragged.clone())
                }
            })
            // The dragged tab shows faded where it would land.
            .when(self.dragging_tab == Some(id), |row| row.opacity(0.35))
            // Lit while another tab is held over it, to split with it.
            .when(self.split_target() == Some(id), |row| {
                row.bg(rgba(colors().glass_active))
                    .border_1()
                    .border_color(rgba(colors().text_faint))
            })
            .group(group.clone())
            .flex()
            .items_center()
            .gap_2()
            .h(px(34.))
            .pl(px(10.))
            .pr(px(4.))
            .rounded_full()
            .text_sm()
            .text_color(label_color)
            .when(!selected, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(rgba(colors().glass_hover)))
                    .active(|style| style.bg(rgba(colors().glass_active)))
            })
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    // A click in the name being typed is not a click on the tab.
                    if this.is_renaming_tab(id) {
                        return;
                    }
                    log::debug!(target: "input", "tab {id} clicked");
                    if event.click_count() == 2 {
                        this.start_tab_rename(id, window, cx);
                    } else {
                        this.activate(id, window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event, _, cx| this.open_tab_menu(id, event, cx)),
            )
            .when(self.tab_menu_is_on(id), |row| {
                row.bg(rgba(colors().glass_hover))
            })
            // A turning arc where the icon is while the tab's page loads.
            .child(match tab.webview.as_ref() {
                Some(page) if page.read(cx).is_loading() => {
                    Self::render_loading_mark(id, label_color.into())
                }
                _ => Self::render_tab_icon(tab, label_color.into()),
            })
            .child(self.render_tab_label(tab, cx))
            .children(self.render_request_mark(tab, cx))
            .children(Self::render_call_indicator(tab, cx))
            .children(Self::render_pinned_context_indicator(tab, cx))
            .children(self.render_crash_mark(tab, cx))
            .children(self.render_unread_badge(tab, cx))
            .children(self.render_audio_button(tab, cx))
            // Like a pinned tab's, these take no room until the pointer is
            // on the row, so a title is not cut short by buttons it can't see.
            .when(
                !tab.pinned && self.hovered_tab == Some(id) && self.dragging_tab.is_none(),
                |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .when(can_split, |buttons| {
                                buttons.child(
                                    self.tab_button(
                                        ElementId::NamedInteger("split-tab".into(), id),
                                        "layout-columns",
                                        cx,
                                        move |this, window, cx| this.add_to_split(id, window, cx),
                                    )
                                    .labelled(t("添加到分屏视图", "Add to Split View")),
                                )
                            })
                            .child(
                                self.tab_button(
                                    ElementId::NamedInteger("close-tab".into(), id),
                                    "x",
                                    cx,
                                    move |this, window, cx| this.close_tab(id, window, cx),
                                )
                                .labelled(t("关闭标签页", "Close Tab")),
                            ),
                    )
                },
            )
            // Two buttons would cut long titles short, so they take no room
            // until they show. `group_hover` can't do that: it is not applied
            // during layout.
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hovered_tab = Some(id);
                } else if this.hovered_tab == Some(id) {
                    this.hovered_tab = None;
                }
                cx.notify();
            }))
            .when(
                tab.pinned && self.hovered_tab == Some(id) && self.dragging_tab.is_none(),
                |this| {
                    // One element, so the row's gap does not come between the
                    // two: their tiles sit as far apart as from the row's edge.
                    this.child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .when(can_split, |buttons| {
                                buttons.child(
                                    self.tab_button(
                                        ElementId::NamedInteger("split-pin".into(), id),
                                        "layout-columns",
                                        cx,
                                        move |this, window, cx| this.add_to_split(id, window, cx),
                                    )
                                    .labelled(t("添加到分屏视图", "Add to Split View")),
                                )
                            })
                            .when(loaded, |buttons| {
                                buttons.child(
                                    self.tab_button(
                                        ElementId::NamedInteger("unload-tab".into(), id),
                                        "minus",
                                        cx,
                                        move |this, window, cx| this.close_tab(id, window, cx),
                                    )
                                    .labelled(t("休眠标签页", "Unload Tab")),
                                )
                            })
                            .child(
                                self.tab_button(
                                    ElementId::NamedInteger("remove-pin".into(), id),
                                    "x",
                                    cx,
                                    move |this, window, cx| this.remove_tab_asking(id, window, cx),
                                )
                                .labelled(t("取消固定", "Remove Pin")),
                            ),
                    )
                },
            )
    }

    fn open_tab_menu(&mut self, id: u64, event: &MouseDownEvent, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.tab_menu = Some((id, event.position));
        cx.notify();
    }

    fn tab_menu_is_on(&self, id: u64) -> bool {
        self.tab_menu.is_some_and(|(menu, _)| menu == id)
    }

    /// What a screen reader calls a tab: its name in the sidebar, or its
    /// address when it has none.
    fn tab_accessible_label(&self, tab: &Tab, cx: &App) -> SharedString {
        let label = self.row_title(tab, cx);
        if label.trim().is_empty() {
            SharedString::from(tab.url(cx))
        } else {
            SharedString::from(label)
        }
    }

    /// The space's favorites: a grid of icons above its pins, four to a row.
    /// While a tab is dragged with none yet,
    /// there is somewhere to drop it.
    fn render_favorites(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let favorites = &self.space().favorites;
        if favorites.is_empty() {
            return self.dragging_tab.is_some().then(|| {
                Self::tab_drop_zone(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .h(px(FAVORITE_HEIGHT))
                        .mb(px(4.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(rgba(colors().stroke))
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .child(t("拖放到此处以添加到收藏夹", "Drop here for Favorites")),
                    DropSlot::FavoritesEnd,
                    cx,
                )
                .into_any_element()
            });
        }
        let columns = favorites.len().min(FAVORITE_COLUMNS) as u16;
        Some(
            div()
                .id("favorites")
                .role(Role::TabList)
                .aria_label(t("收藏夹", "Favorites"))
                .grid()
                .grid_cols(columns)
                .flex_shrink_0()
                .gap(px(6.))
                .mb(px(4.))
                .children(favorites.iter().map(|tab| self.render_favorite(tab, cx)))
                .into_any_element(),
        )
    }

    /// A favorite: the site's icon on a tile, faint until it is loaded.
    fn render_favorite(&self, tab: &Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let id = tab.id;
        let selected = self.active == Some(id);
        let shown_icon: AnyElement = match tab.favicon.as_ref() {
            Some(favicon) => gpui::img(ImageSource::Render(favicon.clone()))
                .size(px(20.))
                .rounded(px(4.))
                .into_any_element(),
            None => icon(tab.icon, rgba(colors().text_dim)).into_any_element(),
        };
        let tile = if selected {
            glass(div())
        } else {
            div()
                .border_1()
                .border_color(gpui::transparent_black())
                .bg(rgba(colors().glass))
        };
        let dragged = DraggedTab {
            id,
            title: SharedString::from(tab.label(cx)),
            icon: tab.icon,
            favicon: tab.favicon.clone(),
            ground: self.space().theme.tint().0,
            joining: self.tab_joining(),
        };
        Self::tab_drop_zone(tile, DropSlot::Favorite(id), cx)
            .id(ElementId::NamedInteger("favorite".into(), id))
            .role(Role::Tab)
            .aria_label(self.tab_accessible_label(tab, cx))
            .aria_selected(selected)
            .on_drag(dragged, {
                // Where in it the pointer has hold of it: what a drag's
                // moves carry is this value, not the view made here.
                let held = self.tab_grab();
                move |dragged, grab, _, cx| {
                    held.set(grab);
                    cx.new(|_| dragged.clone())
                }
            })
            .when(self.dragging_tab == Some(id), |tile| tile.opacity(0.35))
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .min_w_0()
            .h(px(FAVORITE_HEIGHT))
            .rounded(px(10.))
            .cursor_pointer()
            .when(!selected, |tile| {
                tile.hover(|style| style.bg(rgba(colors().glass_hover)))
                    .active(|style| style.bg(rgba(colors().glass_active)))
            })
            .when(self.tab_menu_is_on(id), |tile| {
                tile.bg(rgba(colors().glass_active))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.activate(id, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event, _, cx| this.open_tab_menu(id, event, cx)),
            )
            .child(
                div()
                    .when(tab.webview.is_none() || tab.crashed.is_some(), |unloaded| {
                        unloaded.opacity(0.6)
                    })
                    .child(shown_icon),
            )
            .children(
                self.render_request_mark(tab, cx)
                    .map(|mark| div().absolute().top(px(5.)).right(px(5.)).child(mark))
                    // The unread count takes the same corner, when nothing
                    // more pressing is there.
                    .or_else(|| {
                        self.render_unread_badge(tab, cx)
                            .map(|badge| div().absolute().top(px(3.)).right(px(3.)).child(badge))
                    }),
            )
    }

    /// What a right-click on a tab offers. It floats where the tab was
    /// clicked, kept inside the sidebar: a windowed page would cover it.
    fn render_tab_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (id, position) = self.tab_menu?;
        let tab = self.all_tabs().find(|tab| tab.id == id)?;
        let top_tabs = self.is_top_tabs();
        let left = if top_tabs {
            let max_left = (f32::from(window.viewport_size().width) - TAB_MENU_WIDTH - 6.).max(6.);
            position.x.min(px(max_left)).max(px(6.))
        } else {
            position
                .x
                .min(px(self.visible_sidebar_width - TAB_MENU_WIDTH - 6.))
                .max(px(6.))
        };
        let favorite = self.favorite_index(id).is_some();
        let (loaded, pinned) = (tab.webview.is_some(), tab.pinned);
        let split = self.links.splits.partner(id).is_some();
        let can_split = !favorite && !split && self.active.is_some_and(|active| active != id);
        let in_folder = tab.folder.is_some();
        let action = |run: fn(&mut Self, u64, &mut Window, &mut Context<Self>)| {
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                this.tab_menu = None;
                run(this, id, window, cx);
                cx.notify();
            })
        };
        let move_targets: Vec<(usize, String, u32)> = if !self.is_private() && self.spaces.len() > 1
        {
            self.spaces
                .iter()
                .enumerate()
                .filter(|(idx, _)| *idx != self.current)
                .map(|(idx, space)| (idx, space.name.clone(), space.theme.accent()))
                .collect()
        } else {
            Vec::new()
        };
        let (remove_label, remove_danger): (&'static str, bool) = if favorite {
            (t("移除收藏", "Remove Favorite"), true)
        } else if pinned {
            (t("取消固定", "Remove Pin"), true)
        } else {
            (t("关闭标签页", "Close Tab"), false)
        };
        let menu = menu_surface()
            .id("tab-menu")
            .role(Role::Menu)
            .occlude()
            .w(px(TAB_MENU_WIDTH))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.tab_menu = None;
                cx.notify();
            }))
            .when(pinned && loaded, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-unload",
                        "minus",
                        t("休眠标签页", "Unload Tab"),
                        false,
                    )
                    .on_click(action(|this, id, window, cx| {
                        this.close_tab(id, window, cx)
                    })),
                )
            })
            // A favorite is only an icon, so it has no name to show.
            .when(!favorite, |menu| {
                menu.child(
                    menu_item("tab-menu-rename", "pencil", t("重命名", "Rename"), false).on_click(
                        action(|this, id, window, cx| this.start_tab_rename(id, window, cx)),
                    ),
                )
                .child(
                    menu_item(
                        "tab-menu-favorite",
                        "star",
                        t("添加到收藏夹", "Add to Favorites"),
                        false,
                    )
                    .on_click(action(|this, id, _, cx| this.add_to_favorites(id, cx))),
                )
            })
            .child(
                menu_item(
                    "tab-menu-duplicate",
                    "copy",
                    t("复制标签页", "Duplicate Tab"),
                    false,
                )
                .on_click(action(|this, id, window, cx| {
                    this.duplicate_tab(id, window, cx)
                })),
            )
            .when(can_split, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-split",
                        "layout-columns",
                        t("在分屏视图中打开", "Open in Split View"),
                        false,
                    )
                    .on_click(action(|this, id, window, cx| {
                        this.split_with(id, window, cx)
                    })),
                )
            })
            .when(split, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-separate",
                        "layout-columns",
                        t("拆分分屏视图", "Separate Split View"),
                        false,
                    )
                    .on_click(action(|this, id, _, cx| this.separate_split(id, cx))),
                )
            })
            .when(pinned && !favorite, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-folder",
                        "folder",
                        t("新建文件夹", "New folder"),
                        false,
                    )
                    .on_click(action(|this, id, window, cx| {
                        this.new_folder_around(id, window, cx)
                    })),
                )
            })
            .when(in_folder, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-unfile",
                        "folder",
                        t("移出文件夹", "Move out of folder"),
                        false,
                    )
                    .on_click(action(|this, id, _, cx| this.move_out_of_folder(id, cx))),
                )
            })
            .child(
                menu_item(
                    "tab-menu-pin",
                    "pin",
                    if favorite {
                        t("移至固定标签页", "Move to Pinned")
                    } else if pinned {
                        t("取消固定", "Unpin")
                    } else {
                        t("固定标签页", "Pin Tab")
                    },
                    false,
                )
                .on_click(action(|this, id, _, cx| this.toggle_pin(id, cx))),
            )
            .when(!self.is_private(), |menu| {
                let agent_pinned = crate::agent::pinned_context::is_pinned(id, cx);
                menu.child(
                    menu_item(
                        "tab-menu-agent-pin",
                        "map-pin",
                        if agent_pinned {
                            t("取消为 Agent 固定", "Unpin from Agents")
                        } else {
                            t("为 Agent 固定", "Pin for Agents")
                        },
                        false,
                    )
                    .on_click(action(|this, id, window, cx| {
                        this.toggle_pin_context_for_tab(id, window, cx)
                    })),
                )
            })
            .when(!move_targets.is_empty(), |menu| {
                menu.child(menu_separator())
                    .child(
                        div()
                            .px(px(10.))
                            .py(px(4.))
                            .text_xs()
                            .text_color(rgba(colors().text_faint))
                            .child(t("移至空间", "Move to Space")),
                    )
                    .children(move_targets.into_iter().map(|(target_idx, name, accent)| {
                        div()
                            .id(ElementId::NamedInteger(
                                "tab-menu-move-space".into(),
                                target_idx as u64,
                            ))
                            .role(Role::MenuItem)
                            .aria_label(SharedString::from(tf(
                                || format!("移至 {name}"),
                                || format!("Move to {name}"),
                            )))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .h(px(30.))
                            .pl_2()
                            .pr_3()
                            .rounded(px(8.))
                            .text_sm()
                            .text_color(rgba(colors().text))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(colors().glass_hover)))
                            .active(|style| style.bg(rgba(colors().glass_active)))
                            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                                this.tab_menu = None;
                                this.move_tab_to_space(id, target_idx, window, cx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .size(px(16.))
                                    .child(div().size(px(7.)).rounded_full().bg(rgb(accent))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(SharedString::from(name)),
                            )
                    }))
            })
            .child(menu_separator())
            .child(
                menu_item(
                    "tab-menu-remove",
                    if remove_danger { "trash" } else { "x" },
                    remove_label,
                    remove_danger,
                )
                .on_click(action(|this, id, window, cx| {
                    this.remove_tab_asking(id, window, cx)
                })),
            );
        let menu = if top_tabs {
            let menu_bounds = self.tab_menu_bounds.clone();
            menu.relative().child(
                canvas(
                    move |bounds, window, _| {
                        if menu_bounds.get() != Some(bounds) {
                            menu_bounds.set(Some(bounds));
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        } else {
            menu
        };
        Some(gpui::deferred(
            gpui::anchored()
                .position(point(left, position.y))
                .snap_to_window_with_margin(px(8.))
                .child(menu),
        ))
    }

    fn render_sidebar(
        &self,
        layout: SidebarLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let show_sidebar_toast = toast_placement(
            self.toast.is_some(),
            self.page_is_windowed(cx),
            self.is_top_tabs(),
        ) == ToastPlacement::Sidebar;
        let toast_line = show_sidebar_toast
            .then(|| self.toast.clone())
            .flatten()
            .map(|toast| {
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .h(px(28.))
                    .px_2()
                    .text_xs()
                    .text_color(rgba(colors().text))
                    .child(toast)
            });

        div()
            .flex()
            .flex_col()
            // Without flex_shrink_0 the sidebar gets squeezed: the webview element
            // reports no intrinsic width, so the flex_1 sibling takes the space.
            .flex_shrink_0()
            .w(px(self.visible_sidebar_width))
            .h_full()
            .pl(px(SIDEBAR_PAD_X))
            .pr(px(SIDEBAR_PAD_X))
            .pb(px(10.))
            .gap(px(2.))
            .drag_over::<gpui::ExternalPaths>(|style, _, _, _| style.bg(rgba(colors().glass_hover)))
            .on_drop(cx.listener(Self::open_dropped_files))
            .child(self.render_titlebar(layout, cx))
            .children(self.render_sidebar_filter_bar(cx))
            .children(self.render_favorites(cx))
            .child(self.render_space_tabs(cx))
            .children(self.render_recent_records(cx))
            .children(self.render_downloads(cx))
            .children(self.render_sharing(cx))
            .children(self.render_media_controls(cx))
            .children(toast_line)
            .children(self.render_space_switcher_strip(cx))
            .children(self.render_tab_menu(window, cx))
            .children(self.render_folder_menu(cx))
    }

    /// Collects deduplicated recent records (closed tabs, archived tabs, and
    /// profile history), excluding open tabs and URLs cleared from the sidebar
    /// Recent footer.
    fn collect_recent_candidates(
        &self,
        apply_filter: bool,
        limit: usize,
        cx: &App,
    ) -> Vec<(String, String)> {
        let mut seen_urls: HashSet<String> = self.all_tabs().map(|tab| tab.url(cx)).collect();
        let filter_query = apply_filter
            .then(|| self.sidebar_filter.trim().to_lowercase())
            .filter(|q| !q.is_empty());
        let (archived_entries, history_entries) = if self.is_private() {
            (Vec::new(), Vec::new())
        } else {
            let profile = profile_key(self.space().profile.as_deref());
            let history = crate::history::History::global(cx)
                .read(cx)
                .recent(&profile, 10)
                .into_iter()
                .map(|entry| (entry.url, entry.title))
                .collect();
            let archived = crate::archive::recent(8)
                .into_iter()
                .map(|item| (item.url, item.title))
                .collect();
            (archived, history)
        };

        collect_recent_candidates_from_sources(
            self.is_private(),
            &self.closed,
            archived_entries,
            history_entries,
            &mut seen_urls,
            &self.recent_cleared_urls,
            filter_query.as_deref(),
            limit,
        )
    }

    /// Clears the sidebar Recent footer without erasing `Cmd+Shift+T` or full
    /// browser history.
    fn clear_recent_records(&mut self, cx: &mut Context<Self>) {
        for (url, _) in self.collect_recent_candidates(false, usize::MAX, cx) {
            self.recent_cleared_urls
                .insert(url, RECENT_CLEARED_URLS_CAP);
        }
        self.recent_open = false;
        cx.notify();
    }

    /// Bottom-anchored, collapsed-by-default Recent footer: expands on click
    /// (or while filtering) to show up to 5 records alongside a `Clear` button,
    /// and hides completely when empty.
    fn render_recent_records(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let records = self.collect_recent_candidates(true, 5, cx);
        if records.is_empty() {
            return None;
        }
        let filtering = !self.sidebar_filter.trim().is_empty();
        let expanded = self.recent_open || filtering;
        let count = records.len();

        let header = div()
            .h(px(26.))
            .px(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .child(
                div()
                    .id("recent-records-toggle")
                    .role(Role::Button)
                    .aria_label(t("展开或收起最近记录", "Toggle recent records"))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(4.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(colors().glass_hover))
                            .text_color(rgba(colors().text_dim))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.recent_open = !this.recent_open;
                        cx.notify();
                    }))
                    .child(icon(
                        if expanded {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        rgba(colors().text_faint),
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(colors().text_faint))
                            .child(tf(
                                || format!("最近记录（{count}）"),
                                || format!("Recent ({count})"),
                            )),
                    ),
            )
            .when(expanded, |row| {
                row.child(
                    div()
                        .id("recent-records-clear")
                        .role(Role::Button)
                        .aria_label(t("清除最近记录", "Clear recent records"))
                        .flex_shrink_0()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded_full()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .hover(|style| {
                            style
                                .bg(rgba(colors().glass_hover))
                                .text_color(rgba(colors().text))
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.clear_recent_records(cx);
                        }))
                        .child(t("清除", "Clear")),
                )
            });

        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(2.))
                .pt(px(6.))
                .border_t_1()
                .border_color(rgba(colors().stroke))
                .child(header)
                .when(expanded, |section| {
                    section.children(records.into_iter().enumerate().map(|(idx, (url, title))| {
                        let open_url = url.clone();
                        div()
                            .id(ElementId::NamedInteger("recent-record".into(), idx as u64))
                            .role(Role::Button)
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .h(px(28.))
                            .px(px(8.))
                            .rounded_full()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgba(colors().text_dim))
                            .hover(|style| {
                                style
                                    .bg(rgba(colors().glass_hover))
                                    .text_color(rgba(colors().text))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_tab(open_url.clone(), window, cx);
                            }))
                            .child(icon("world", rgba(colors().text_faint)))
                            .child(div().flex_1().min_w_0().truncate().child(title))
                    }))
                })
                .into_any_element(),
        )
    }

    /// The current space: its pinned tabs, a divider that clears Today,
    /// Today's tabs, and the `+` pill button.
    fn render_space_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let today = &self.tabs()[self.pinned_count()..];
        let shown_pins = self.pin_rows();
        let offset = self.space_offset();
        let query = self.sidebar_filter.trim().to_lowercase();
        let filtering = !query.is_empty();
        let matches_filter = |tab: &Tab, cx: &App| {
            !filtering
                || tab.label(cx).to_lowercase().contains(&query)
                || tab.url(cx).to_lowercase().contains(&query)
        };

        let tabs = div()
            .id("space-tabs")
            .role(Role::TabList)
            .aria_label(t("标签页", "Tabs"))
            .overflow_y_scroll()
            .relative()
            .left(px(offset))
            .opacity((1. - offset.abs() / 160.).clamp(0.25, 1.))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(2.))
            // Above the first pin, a place to drop a tab while one is dragged.
            // It lies over the rows' edge and takes no room of its own: the
            // list stays where it is when a drag begins.
            .when(cx.has_active_drag(), |this| {
                this.child(Self::edge_drop_zone(DropSlot::PinnedStart, 0., cx))
            })
            .when(!filtering, |this| {
                this.children(self.render_pin_rows(&shown_pins, cx))
            })
            .when(filtering, |this| {
                this.children(self.tabs()[..self.pinned_count()].iter().filter_map(|tab| {
                    if self.has_own_row(tab.id) && matches_filter(tab, cx) {
                        Some(self.render_tab_row(tab, cx))
                    } else {
                        None
                    }
                }))
            })
            // Below every folder, a tab can drop back out of them.
            .when(cx.has_active_drag() && !shown_pins.is_empty(), |this| {
                this.child(Self::edge_drop_zone(DropSlot::PinnedEnd, -5., cx))
            })
            // While a tab is dragged there is somewhere to drop it to pin it,
            // even with nothing pinned yet or the pins folded away.
            .when(
                shown_pins.is_empty() && self.dragging_tab.is_some(),
                |this| {
                    this.child(Self::tab_drop_zone(
                        div()
                            .flex()
                            .items_center()
                            .h(px(34.))
                            .px_2()
                            .rounded_full()
                            .border_1()
                            .border_color(rgba(colors().stroke))
                            .text_xs()
                            .text_color(rgba(colors().text_faint))
                            .child(t("拖放到此处以固定", "Drop here to pin")),
                        DropSlot::PinnedStart,
                        cx,
                    ))
                },
            )
            .when(
                !shown_pins.is_empty() || today.iter().any(|tab| Some(tab.id) != self.active),
                |this| {
                    this.child(Self::tab_drop_zone(
                        // The tab showing stays, so it alone is nothing to clear.
                        self.render_today_divider(
                            today.iter().any(|tab| Some(tab.id) != self.active),
                            cx,
                        ),
                        DropSlot::TodayStart,
                        cx,
                    ))
                },
            )
            .children(today.iter().filter_map(|tab| {
                if self.has_own_row(tab.id) && matches_filter(tab, cx) {
                    Some(self.render_tab_row(tab, cx))
                } else {
                    None
                }
            }))
            // Directly below open tabs: full-width rounded `+` pill button.
            .child(Self::tab_drop_zone(
                div()
                    .id("new-tab")
                    .role(Role::Button)
                    .aria_label(t("新建标签页", "New Tab"))
                    .mt(px(4.))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .h(px(34.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgba(colors().stroke))
                    .text_sm()
                    .text_color(rgba(colors().text_dim))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(colors().glass_hover))
                            .text_color(rgba(colors().text))
                    })
                    .active(|style| style.bg(rgba(colors().glass_active)))
                    .on_click(cx.listener(|this, _, window, cx| this.open_new_tab_home(window, cx)))
                    .child(icon("plus", rgba(colors().text_dim))),
                DropSlot::TodayEnd,
                cx,
            ))
            .child(Self::tab_drop_zone(
                div()
                    .flex_1()
                    .min_h(px(12.))
                    .on_mouse_down(MouseButton::Left, window_drag_handle),
                DropSlot::TodayEnd,
                cx,
            ));
        // The swipe is heard by a frame that stays put. Heard by the tabs
        // themselves, they slid out from under the pointer mid-swipe and never
        // learned that the fingers had lifted.
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_scroll_wheel(cx.listener(Self::on_sidebar_scroll))
            .child(tabs)
    }

    /// Compact bottom Space Switcher strip with live Agent & Unread badges.
    fn render_space_switcher_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.is_private()
            || (self.spaces.len() <= 1 && !self.spaces.iter().any(|s| s.control.is_some()))
        {
            return None;
        }
        let pills = self.spaces.iter().enumerate().map(|(index, space)| {
            let is_active = index == self.current;
            let has_agent = space.control.is_some();
            let needs_attention = space
                .control
                .as_ref()
                .is_some_and(|c| c.mark.hub_summary().4);
            let badge =
                agent_pip::space_badge_color(has_agent, needs_attention, space.delivered_unread);
            let label: SharedString = if space.name.trim().is_empty() {
                tf(
                    || format!("空间 {}", index + 1),
                    || format!("Space {}", index + 1),
                )
                .into()
            } else {
                space.name.clone().into()
            };

            div()
                .id(("sidebar-space-pill", space.id))
                .role(Role::Button)
                .aria_label(label)
                .relative()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded(px(7.))
                .cursor_pointer()
                .when(is_active, |pill| {
                    pill.bg(rgba(colors().glass_active))
                        .border_1()
                        .border_color(rgba(colors().stroke))
                })
                .when(!is_active, |pill| {
                    pill.hover(|style| style.bg(rgba(colors().glass_hover)))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.enter_space(index, None, window, cx);
                }))
                .child(Self::render_space_icon(
                    space,
                    is_active || has_agent || space.delivered_unread,
                ))
                .when_some(badge, |pill, badge_color| {
                    let dot = div()
                        .absolute()
                        .top(px(2.))
                        .right(px(2.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(rgba(badge_color));
                    if has_agent || needs_attention {
                        pill.child(
                            dot.with_animation(
                                ("sidebar-space-badge", space.id),
                                Animation::new(Duration::from_millis(1600))
                                    .repeat()
                                    .with_easing(gpui::ease_in_out)
                                    .with_max_fps(PULSE_FPS),
                                |dot, delta| {
                                    let pulse = 1. - (2. * delta - 1.).abs();
                                    dot.opacity(0.4 + 0.6 * pulse)
                                },
                            ),
                        )
                    } else if space.delivered_unread {
                        // Dims and comes back a few times, then stays lit.
                        pill.child(
                            dot.with_animation(
                                ("sidebar-space-badge-delivered", space.id),
                                Animation::new(Duration::from_millis(
                                    (1600. * DELIVERED_PULSES) as u64,
                                ))
                                .with_max_fps(PULSE_FPS),
                                |dot, delta| {
                                    let cycle =
                                        gpui::ease_in_out((delta * DELIVERED_PULSES).fract());
                                    let dip = 1. - (2. * cycle - 1.).abs();
                                    dot.opacity(1. - 0.6 * dip)
                                },
                            ),
                        )
                    } else {
                        pill.child(dot)
                    }
                })
        });

        Some(
            div()
                .id("sidebar-space-switcher")
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .mt(px(4.))
                .pt(px(6.))
                .border_t_1()
                .border_color(rgba(colors().stroke))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(3.))
                        .overflow_hidden()
                        .children(pills),
                )
                .child(
                    div()
                        .id("sidebar-space-add")
                        .role(Role::Button)
                        .aria_label(t("空间概览", "Spaces Overview"))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(24.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(colors().glass_hover)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_spaces_overview(window, cx);
                        }))
                        .child(icon("plus", rgba(colors().text_dim))),
                )
                .into_any_element(),
        )
    }

    /// A space's icon or emoji, or a dot in its color when it has neither.
    fn render_space_icon(space: &Space, bright: bool) -> AnyElement {
        let color = if bright {
            rgb(space.theme.accent())
        } else {
            rgba(colors().text_faint)
        };
        // An uploaded logo keeps its light and dark parts, in greys unless
        // asked for in color: drawn as one color like the built-in icons,
        // its details would merge.
        if let Some((name, in_color)) = custom_icon(&space.icon) {
            return gpui::img(SharedString::from(format!(
                "{}/{name}",
                crate::assets::SPACE_ICON_DIR
            )))
            .size(px(16.))
            .flex_shrink_0()
            .grayscale(!in_color)
            .opacity(if bright { 1. } else { 0.5 })
            .into_any_element();
        }
        // Filled in, as Arc's are: in outline a space's icon reads as an
        // empty frame beside the tabs' own icons.
        if is_symbol(&space.icon) {
            return icon(&filled_symbol(&space.icon), color).into_any_element();
        }
        if space.icon.is_empty() {
            let dot = color;
            return div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .size(px(16.))
                .child(div().size(px(7.)).rounded_full().bg(dot))
                .into_any_element();
        }
        div()
            .flex()
            .flex_shrink_0()
            .justify_center()
            .w(px(16.))
            .text_size(px(13.))
            .opacity(if bright { 1. } else { 0.5 })
            .child(SharedString::from(space.icon.clone()))
            .into_any_element()
    }

    /// The line between pinned tabs and Today, with Arc's button that clears
    /// Today.
    fn render_today_divider(&self, can_clear: bool, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(22.))
            .px_2()
            .child(div().flex_1().h(px(1.)).bg(rgba(colors().stroke)))
            .when(can_clear, |row| {
                row.child(
                    div()
                        .id("clear-today")
                        .role(Role::Button)
                        .aria_label(t("清除今日标签页", "Clear Today's Tabs"))
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgba(colors().text_dim)))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.clear_unpinned(window, cx)),
                        )
                        .child(t("↓ 清除", "↓ Clear")),
                )
            })
    }

    /// Where you are, as Arc shows it: just the host of a web page, without
    /// `www.`. Other addresses (files, extension pages) show in full, the
    /// host bright and the rest dimmed. Truncates at the start, so the end
    /// of a host, which says whose site it is, always shows; the command bar
    /// has the whole URL.
    fn render_url(url: &str) -> impl IntoElement {
        // `accounts.google.com.security-check.evil.tld` must not be cut down
        // to what it is pretending to be.
        let text = div()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis_start()
            .text_size(px(14.));
        if url.is_empty() {
            return text
                .text_color(rgba(colors().text_faint))
                .child(t("搜索或输入网址...", "Search or Enter URL..."));
        }
        let scheme = url
            .split_once(':')
            .map(|(scheme, _)| scheme.to_ascii_lowercase());
        if matches!(scheme.as_deref(), Some("http" | "https")) {
            let host = display_host(url);
            if !host.is_empty() {
                // The names before the site itself are dimmer than it.
                let names = HighlightStyle {
                    color: Some(rgba(colors().text_dim).into()),
                    ..Default::default()
                };
                let site = site_start(&host);
                return text
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(colors().text))
                    .child(
                        StyledText::new(SharedString::from(host))
                            .with_highlights((site > 0).then_some((0..site, names))),
                    );
            }
        }
        let host = HighlightStyle {
            color: Some(rgba(colors().text).into()),
            ..Default::default()
        };
        text.text_color(rgba(colors().text_dim)).child(
            StyledText::new(SharedString::from(url.to_string()))
                .with_highlights(host_range(url).map(|range| (range, host))),
        )
    }

    /// The page, as a rounded card that floats on the glass.
    fn render_page(
        &self,
        webview: Entity<Webview>,
        radius: f32,
        bottom_only: bool,
        suppress_shadow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // The loading sweep is drawn over the page, so a windowed page (a
        // native view on top of gpui) would hide it.
        let is_loading = webview.read(cx).is_loading() && !webview.read(cx).is_windowed();

        // An agent's page has the agent's cursor on top.
        let cursor = self.render_agent_cursor();
        let guard = self.render_agent_guard(cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .when(bottom_only, |page| {
                page.rounded_bl(px(radius)).rounded_br(px(radius))
            })
            .when(!bottom_only, |page| page.rounded(px(radius)))
            .overflow_hidden()
            // Not a card when it is all of the window, as on a first run:
            // its shadow would fall on the strip above it.
            .when(!self.onboarding && !suppress_shadow, |page| {
                page.shadow(page_card_shadow())
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(div().size_full().child(webview))
                    // While the agent has the window, the page takes
                    // nothing from the person.
                    .children(guard)
                    .children(cursor),
            )
            // A sliver of light that sweeps across the top while a page loads.
            // gpui draws it over the page, which a native child view could not do.
            .when(is_loading, |this| {
                this.child(
                    div().absolute().top_0().left_0().w_full().h(px(2.)).child(
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            .w(relative(0.3))
                            .rounded_full()
                            .bg(linear_gradient(
                                90.,
                                linear_color_stop(rgba(colors().accent & 0xffffff00), 0.),
                                linear_color_stop(rgba(colors().accent), 1.),
                            ))
                            .with_animation(
                                "loading",
                                Animation::new(Duration::from_millis(1100))
                                    .repeat()
                                    .with_easing(gpui::ease_in_out)
                                    .with_max_fps(MOTION_FPS),
                                |bar, delta| bar.left(relative(-0.3 + delta * 1.3)),
                            ),
                    ),
                )
            })
    }

    /// Whether the active page is a native view, which gpui cannot draw over.
    /// Overlays then sit beside the page instead of on it.
    fn page_is_windowed(&self, cx: &App) -> bool {
        self.active_webview()
            .is_some_and(|webview| webview.read(cx).is_windowed())
    }

    /// Floats over the page's top right corner, or, over a windowed page,
    /// sits above it as a strip the way Chrome's does.
    fn render_find_bar(&self, floating: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let find = self.find.as_ref().expect("only rendered while finding");
        let has_text = !find.input.read(cx).text().is_empty();

        floating_glass()
            .id("find-bar")
            .role(Role::Group)
            .aria_label(t("在页面中查找", "Find in page"))
            .on_key_down(cx.listener(Self::on_find_key))
            .when(floating, |bar| {
                bar.absolute().top(px(12.)).right(px(16.)).w(px(320.))
            })
            .when(!floating, |bar| bar.w_full().flex_shrink_0().mb(px(8.)))
            .h(px(40.))
            .pl_3()
            .pr_1()
            .rounded(px(12.))
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(icon("search", rgba(colors().text_dim)))
            .child(find.input.clone())
            .children(self.render_find_count(cx))
            .child(
                self.icon_button(
                    "find-previous",
                    "arrow-left",
                    has_text,
                    cx,
                    |this, _, cx| this.find_step(false, cx),
                )
                .labelled(t("上一个匹配项", "Previous Match")),
            )
            .child(
                self.icon_button("find-next", "arrow-right", has_text, cx, |this, _, cx| {
                    this.find_step(true, cx)
                })
                .labelled(t("下一个匹配项", "Next Match")),
            )
            .child(
                self.icon_button("find-close", "x", true, cx, |this, window, cx| {
                    this.close_find(window, cx)
                })
                .labelled(t("关闭查找", "Close Find")),
            )
    }

    fn render_toast(&self, text: SharedString) -> impl IntoElement {
        div()
            .absolute()
            .bottom(px(20.))
            .left_0()
            .w_full()
            .flex()
            .justify_center()
            .child(
                floating_glass()
                    .px_4()
                    .py_2()
                    .rounded_full()
                    .text_sm()
                    .text_color(rgba(colors().text))
                    .child(text)
                    .with_animation(
                        ElementId::NamedInteger("toast".into(), self.toast_generation),
                        Animation::new(Duration::from_millis(220))
                            .with_easing(gpui::ease_out_quint()),
                        |toast, delta| toast.opacity(delta).mt(px(8. * (1. - delta))),
                    ),
            )
    }
}

impl Focusable for BrowserWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for BrowserWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Nothing to draw, and no spaces to draw it from: see `waiting`.
        if self.opening {
            return div().size_full().into_any_element();
        }
        self.render_open(window, cx).into_any_element()
    }
}

impl BrowserWindow {
    fn render_open(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // `shown` runs from 0 (sidebar hidden) to 1 (sidebar out). While it is
        // between, redraw every frame until the slide settles.
        let (shown, revealing) = self.sidebar_progress();
        let (docked, docking) = self.dock_progress();
        let sliding = revealing || docking;
        let onboarding = self.onboarding;
        // A call left in another tab pops out into a window of its own.
        self.sync_call_window(window, cx);
        self.sync_page_fullscreen(window, cx);
        self.sync_split(window, cx);
        self.sync_link_drop(window, cx);
        self.sync_window_title(window, cx);
        // The store's button wears the theme of its tab's space, as it is now.
        self.sync_store_buttons(cx);
        self.sync_install_prompt(window, cx);
        self.reload_moved_tab(window, cx);
        if !docking {
            self.dock_slide = None;
        }
        if sliding {
            log::trace!(target: "perf", "slide frame {shown:.3}");
            window.request_animation_frame();
            // Hold the page at its size with the sidebar hidden, the largest
            // it gets: the whole window.
            if self.held_page.is_none() {
                if let Some(webview) = self.active_webview().filter(|w| w.read(cx).is_windowed()) {
                    webview.read(cx).hold_size(Some(window.viewport_size()));
                    self.held_page = Some(webview);
                }
            }
        } else {
            self.sidebar_slide = None;
            if let Some(webview) = self.held_page.take() {
                webview.read(cx).hold_size(None);
            }
        }
        // A space switch, or a swipe springing back, redraws every frame
        // until it settles.
        let switching = self
            .space_switch
            .as_ref()
            .is_some_and(|switch| eased_since(switch.start, SPACE_SWITCH).is_some());
        let releasing = self
            .swipe_release
            .as_ref()
            .is_some_and(|release| eased_since(release.start, SPACE_SWITCH).is_some());
        if switching {
            if let Some(switch) = self.space_switch.as_mut() {
                switch.pacing.on_frame(Instant::now());
            }
        }
        if switching || releasing {
            window.request_animation_frame();
        }
        if switching || releasing || self.swipe.is_some() {
            perf_frame(if switching { "switch" } else { "swipe" });
        }
        if !switching && self.space_switch.is_some() {
            self.finish_space_switch(false);
        }
        if !releasing {
            self.swipe_release = None;
        }
        self.sync_agent_island(window, cx);

        // The sidebar slides out from under the window's left edge: a clipping
        // frame grows to full width while the sidebar inside moves with it.
        // Kept open, the page moves aside for it; peeking, it floats over the
        // page like a sheet.
        let fullscreen = window.is_fullscreen();
        let chrome = self.chrome_visibility(fullscreen);
        self.visible_sidebar_width = self.sidebar_width.min(Self::sidebar_max_width(window));
        let sidebar_width = self.visible_sidebar_width;
        let windowed = self.page_is_windowed(cx);
        // Both docked and peeking sidebars sit flush against the window's left,
        // top, and bottom edges. Peeking simply overlays the page without
        // pushing `page_left`.
        let floating = shown > docked + 0.001;
        let (card_left, card_top, card_width, card_height) = sidebar_card_rect(
            f32::from(window.viewport_size().height),
            sidebar_width,
            shown,
        );
        let card = Bounds::new(
            point(px(card_left), px(card_top)),
            size(px(card_width), px(card_height)),
        );
        let sidebar = (shown > 0.001).then(|| {
            div()
                .absolute()
                .left(card.origin.x)
                .top(card.origin.y)
                .w(card.size.width)
                .h(card.size.height)
                .overflow_hidden()
                // Floating over an off-screen page, keep the pointer off the
                // page beneath. Kept open, nothing is beneath, and occluding
                // would hide moves over the sidebar from the root, which
                // drags the sidebar's edge.
                .when(floating, |card| card.occlude())
                // Kept open it fades in and out as it slides; floating, it is
                // solid for most of the way, fading only at the very edge.
                .opacity(if floating {
                    (shown * 3.).min(1.)
                } else {
                    shown
                })
                .when(floating, |card| {
                    card.rounded_r(px(FLOATING_SIDEBAR_RADIUS))
                        .border_r_1()
                        .border_color(rgba(colors().stroke))
                        .bg(rgba(floating_sidebar_bg()))
                        .shadow(floating_card_shadow())
                })
                .child(self.render_sidebar(
                    if fullscreen {
                        SidebarLayout::Fullscreen
                    } else {
                        SidebarLayout::Window
                    },
                    window,
                    cx,
                ))
        });
        let inset_island = chrome.show_toolbar;
        let top_tabs = inset_island && self.is_top_tabs();
        let sidebar = sidebar.filter(|_| !top_tabs);
        let page_left = if top_tabs {
            MAIN_ISLAND_INSET
        } else {
            main_island_left(sidebar_width, docked, inset_island)
        };
        let overlay = (!top_tabs && floating).then_some((
            card,
            px(FLOATING_SIDEBAR_RADIUS),
            FLOATING_SIDEBAR_PAGE_OPACITY,
        ));
        if sliding {
            log::debug!(target: "input", "slide: out {shown:.2}, docked {docked:.2}, floating {floating}, windowed {windowed}");
        }
        // Keep traffic lights visible in docked sidebar, collapsed sidebar
        // (sitting in the top toolbar left), top tab strip, Spaces Overview, and
        // native fullscreen (where AppKit hosts them in its auto-hiding titlebar).
        // Hide them during frameless onboarding and non-native page fullscreen.
        let hide_traffic_lights = chrome.hide_traffic_lights;
        let hide_changed = hide_traffic_lights != self.traffic_lights_hidden;
        if hide_changed {
            self.traffic_lights_hidden = hide_traffic_lights;
            crate::window_chrome::set_traffic_lights_hidden(window, hide_traffic_lights);
        }
        let desired_lights_origin = effective_traffic_lights_origin_for_layout(
            inset_island,
            top_tabs,
            self.show_sidebar,
            fullscreen,
        );
        if !hide_traffic_lights
            && (hide_changed || self.traffic_lights_origin != desired_lights_origin)
        {
            self.traffic_lights_origin = desired_lights_origin;
            #[cfg(target_os = "macos")]
            window.set_traffic_light_position(point(
                px(desired_lights_origin.0),
                px(desired_lights_origin.1),
            ));
        }
        let lights = (0., 1.);
        if !hide_traffic_lights && self.traffic_lights_at != lights {
            self.traffic_lights_at = lights;
            crate::window_chrome::place_traffic_lights(window, lights.0, lights.1);
        }
        let is_split = self.active_pane_count() >= 2;
        let (page_radius, bottom_corners_only) =
            webview_corner_spec(inset_island, self.is_agent(), is_split);
        // The side of the page a dragged tab would take lights up, and the
        // cards wait under the page meanwhile: a hole of theirs across its
        // edge would cut into it.
        let drop_spot = self.split_drop_spot(page_radius);
        // What the page or the browser has to say, as cards over the page.
        let notices: Vec<AnyElement> = if drop_spot.is_some() {
            Vec::new()
        } else {
            [
                self.render_fullscreen_notice(),
                self.render_crash_notice(cx),
                self.render_usage_question(cx),
                self.render_move_offer(cx),
                self.render_extension_offer(cx),
                self.render_permission_prompt(cx),
                self.render_password_prompt(cx),
                self.render_app_prompt(cx),
                self.render_page_requests(window, cx),
            ]
            .into_iter()
            .flatten()
            .collect()
        };
        let notice_holes = self.notice_places(notices.len(), window);
        // A round hole in the page under each extension bubble out over it,
        // and one under each card.
        // A sidebar that is only out for the pointer has the page's one
        // big hole to itself, and the others give way to it. While a tab
        // is dragged out of it, it stays out, and what the tab needs over
        // the page has to show too: then its hole is one among the others,
        // each kept clear of it, as two holes cancel where they meet.
        let sidebar_hole = overlay
            .filter(|_| self.dragging_tab.is_some())
            .map(|(card, radius, _)| (card, radius));
        let overlay = overlay.filter(|_| sidebar_hole.is_none());
        let clear_of_sidebar = |(place, radius): (Bounds<Pixels>, Pixels)| match sidebar_hole {
            Some((card, _)) if place.intersects(&card) => {
                let left = card.right();
                (place.right() > left).then(|| {
                    let corner = point(left, place.top());
                    (Bounds::from_corners(corner, place.bottom_right()), radius)
                })
            }
            _ => Some((place, radius)),
        };
        let mut spots = Vec::new();
        spots.extend(drop_spot.and_then(clear_of_sidebar));
        // And one under a tab in hand, which is drawn under the page too.
        let in_hand = self.dragged_tab_spot(&spots).and_then(clear_of_sidebar);
        spots.extend(in_hand);
        spots.extend(sidebar_hole);
        spots.extend(notice_holes.iter().map(|hole| (*hole, px(notice::RADIUS))));
        if !top_tabs || self.tab_menu.is_none() {
            self.tab_menu_bounds.set(None);
        } else if let Some(bounds) = self.tab_menu_bounds.get() {
            spots.push((bounds, px(10.)));
        }
        // Keep page right-click "Move to Space" submenu targets in sync with
        // the window's spaces (empty in private/agent windows or single-space).
        let page_move_targets = if !self.is_private() && !self.is_agent() && self.spaces.len() > 1 {
            self.spaces
                .iter()
                .enumerate()
                .filter(|(idx, _)| *idx != self.current)
                .map(|(_, space)| (space.id, space.name.clone()))
                .collect()
        } else {
            Vec::new()
        };
        page_ui::set_move_space_targets(page_move_targets);
        let page = match (self.render_crash_card(cx), self.active_webview()) {
            (Some(card), _) => card,
            (None, Some(webview)) => {
                webview.read(cx).set_overlay(overlay);
                webview.read(cx).set_overlay_spots(spots.clone());
                if webview.read(cx).corner_radius() != px(page_radius)
                    || webview.read(cx).bottom_corners_only() != bottom_corners_only
                {
                    webview.update(cx, |webview, cx| {
                        webview.set_rounded_corners(px(page_radius), bottom_corners_only);
                        cx.notify();
                    });
                }
                let page = self
                    .render_page(
                        webview,
                        page_radius,
                        bottom_corners_only,
                        inset_island && !is_split,
                        cx,
                    )
                    .into_any_element();
                self.render_split(page, page_radius, overlay, spots, window, cx)
            }
            // A first run, before its page is there: the page's own ground.
            (None, None) if onboarding => div()
                .size_full()
                .bg(rgba(crate::style::onboarding_ground()))
                .into_any_element(),
            (None, None) => self.render_ntp(window, cx).into_any_element(),
        };
        let find_bar = self
            .find
            .is_some()
            .then(|| self.render_find_bar(!windowed, cx));
        let (find_strip, find_overlay) = if windowed {
            (find_bar, None)
        } else {
            (None, find_bar)
        };
        // Over a windowed page, toasts show in the sidebar footer or top tab strip.
        let toast = (toast_placement(self.toast.is_some(), windowed, top_tabs)
            == ToastPlacement::Floating)
            .then(|| self.toast.clone())
            .flatten()
            .map(|text| self.render_toast(text));

        div()
            .track_focus(&self.root_focus)
            .key_context("BrowserWindow")
            .relative()
            // Dragging the sidebar's edge. The drag keeps reaching this view
            // even over the page, because AppKit sends a drag to the view the
            // press started in.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    log::debug!(
                        target: "input",
                        "window down {:?}: sidebar kept {}, peeking {}, out {:?}, docked {:?}, page windowed {}, window {:?}",
                        event.position,
                        this.show_sidebar,
                        this.peeking,
                        this.sidebar_progress(),
                        this.dock_progress(),
                        this.page_is_windowed(cx),
                        window.viewport_size(),
                    )
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                |event, _, _| log::debug!(target: "input", "window up {:?}", event.position),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                this.peek_on_mouse_move(f32::from(event.position.x), window, cx);
                if let Some(grab) = this.sidebar_drag {
                    this.sidebar_width = (f32::from(event.position.x) - grab)
                        .clamp(SIDEBAR_MIN_WIDTH, Self::sidebar_max_width(window));
                    cx.notify();
                }
                if !this.extension_panel_collapsed {
                    if let Some((start_x, start_w)) = this.extension_panel_drag {
                        let max_w = this.extension_panel_max_width(window);
                        this.extension_panel_width = extensions::extension_panel_drag_width(
                            start_x,
                            start_w,
                            f32::from(event.position.x),
                            max_w,
                        );
                        cx.notify();
                    }
                }
                this.resize_split_to(event.position.x, cx);
            }))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DraggedTab>, window, cx| {
                    let dragged = event.drag(cx).id;
                    this.drag_tab_at(dragged, event.event.position, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    this.finish_sidebar_resize(cx);
                    this.finish_extension_panel_resize(cx);
                    this.finish_split_resize(cx);
                    this.drop_tab_at(event.position, window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    this.finish_sidebar_resize(cx);
                    this.finish_extension_panel_resize(cx);
                    this.finish_split_resize(cx);
                    this.drop_tab_at(event.position, window, cx);
                }),
            )
            .flex()
            .flex_row()
            .size_full()
            // The space's theme over the system blur, as Arc tints its
            // windows: first, so everything else draws on top of it. It has
            // no mouse handlers, so the pointer goes straight through.
            .child(self.render_backdrop(window))
            .text_color(rgba(colors().text))
            // Before the page in an agent's space or window hears a key: Esc stops
            // the agent.
            .when(self.current_space_has_agent(), |root| {
                root.capture_key_down(
                    cx.listener(|this, event: &KeyDownEvent, _, cx| this.agent_key(event, cx)),
                )
            })
            .on_action(cx.listener(|this, _: &Minimize, window, cx| this.minimize(window, cx)))
            // The browser's commands: none of them until a first run's
            // welcome page is done with.
            .when(!onboarding, |root| {
        let el = root
            // Tabs
            .on_action(
                cx.listener(|this, _: &NewTab, window, cx| this.open_new_tab_home(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(id) = this.active {
                    this.close_tab(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, window, cx| {
                this.reopen_closed(0, window, cx)
            }));
        macro_rules! on_indexed_actions {
            ($el:expr, $call:ident, [$($act:ty => $idx:expr),* $(,)?]) => {
                $el$(.on_action(cx.listener(|this, _: &$act, w, cx| this.$call($idx, w, cx))))*
            };
        }
        let el = on_indexed_actions!(el, reopen_closed, [
            ReopenClosed1 => 0, ReopenClosed2 => 1, ReopenClosed3 => 2, ReopenClosed4 => 3,
            ReopenClosed5 => 4, ReopenClosed6 => 5, ReopenClosed7 => 6, ReopenClosed8 => 7,
            ReopenClosed9 => 8, ReopenClosed10 => 9,
        ]);
        let el = el
            .on_action(cx.listener(|this, _: &TogglePin, _, cx| {
                if let Some(id) = this.active {
                    this.toggle_pin(id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ClearUnpinnedTabs, window, cx| {
                this.clear_unpinned(window, cx)
            }))
            .on_action(cx.listener(|this, _: &DuplicateTab, window, cx| {
                if let Some(id) = this.active {
                    this.duplicate_tab(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &MuteAllTabs, _, cx| this.set_all_muted(true, cx)))
            .on_action(cx.listener(|this, _: &UnmuteAllTabs, _, cx| this.set_all_muted(false, cx)))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle_tabs(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousTab, window, cx| this.cycle_tabs(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &RecentTab, window, cx| {
                // The tab used before this one, in this space.
                let previous = this
                    .recent
                    .iter()
                    .copied()
                    .find(|id| Some(*id) != this.active && this.in_view(*id));
                if let Some(id) = previous {
                    this.activate(id, window, cx);
                }
            }));
        let el = on_indexed_actions!(el, activate_index, [
            ActivateTab1 => 0, ActivateTab2 => 1, ActivateTab3 => 2, ActivateTab4 => 3,
            ActivateTab5 => 4, ActivateTab6 => 5, ActivateTab7 => 6, ActivateTab8 => 7,
        ]);
        let el = el
            .on_action(cx.listener(|this, _: &ActivateLastTab, w, cx| {
                if let Some(id) = this.sidebar_order().last().copied() {
                    this.activate(id, w, cx);
                }
            }))
            // Spaces
            .on_action(cx.listener(|this, _: &NewSpace, w, cx| this.new_space(w, cx)))
            .on_action(cx.listener(|this, _: &EditSpace, w, cx| this.open_space_editor(w, cx)))
            .on_action(cx.listener(|this, _: &DeleteSpace, w, cx| {
                this.confirm_delete_space(this.current, w, cx)
            }))
            .on_action(cx.listener(|this, _: &NextSpace, w, cx| this.step_space(1, w, cx)))
            .on_action(cx.listener(|this, _: &PreviousSpace, w, cx| this.step_space(-1, w, cx)));
        let el = on_indexed_actions!(el, enter_space_at, [
            ActivateSpace1 => 0, ActivateSpace2 => 1, ActivateSpace3 => 2, ActivateSpace4 => 3,
            ActivateSpace5 => 4, ActivateSpace6 => 5, ActivateSpace7 => 6, ActivateSpace8 => 7,
            ActivateSpace9 => 8,
        ]);
        let el = el
            .on_action(cx.listener(|this, _: &CopyUrl, _, cx| this.copy_url(false, cx)))
            .on_action(cx.listener(|this, _: &CopyUrlAsMarkdown, _, cx| this.copy_url(true, cx)))
            .on_action(
                cx.listener(|this, _: &CopyPageAsMarkdown, _, cx| this.copy_page_as_markdown(cx)),
            )
            .on_action(
                cx.listener(|this, _: &PinContextForAgent, w, cx| {
                    this.toggle_pin_context_for_agent(w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &PasteAndGo, window, cx| this.paste_and_go(window, cx)),
            )
            // Page
            .on_action(cx.listener(|this, _: &FocusAddressBar, window, cx| {
                this.open_command_bar(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Back, _, cx| this.navigate_page(cx, |page| page.go_back())),
            )
            .on_action(cx.listener(|this, _: &Forward, _, cx| {
                this.navigate_page(cx, |page| page.go_forward())
            }))
            .on_action(
                cx.listener(|this, _: &Reload, _, cx| this.navigate_page(cx, |page| page.reload())),
            )
            .on_action(cx.listener(|this, _: &HardReload, _, cx| {
                this.navigate_page(cx, |page| page.reload_ignoring_cache())
            }))
            .on_action(
                cx.listener(|this, _: &ZoomIn, _, cx| {
                    this.with_page(cx, |page| page.zoom(Zoom::In))
                }),
            )
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                this.with_page(cx, |page| page.zoom(Zoom::Out))
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| {
                this.with_page(cx, |page| page.zoom(Zoom::Reset))
            }))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.find_step(true, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.find_step(false, cx)))
            .on_action(cx.listener(|this, _: &ToggleHintMode, _, cx| this.toggle_hint_mode(cx)))
            .on_action(cx.listener(|this, _: &DevTools, _, cx| {
                this.with_page(cx, |page| page.show_dev_tools())
            }));
        // Editing
        let el = crate::actions::on_edit_actions!(el, cx, |this: &mut Self, cmd, w, cx| {
            if cmd == EditCommand::Undo {
                this.undo(w, cx);
            } else {
                this.edit(cmd, w, cx);
            }
        });
        el
            // Window
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleSplitView, w, cx| this.toggle_split(w, cx)))
            .on_action(
                cx.listener(|this, _: &ToggleLittleLinks, _, cx| this.toggle_little_links(cx)),
            )
            .on_action(
                cx.listener(|this, _: &InstallUblockLite, _, cx| this.install_ublock_lite(cx)),
            )
            .on_action(cx.listener(|this, _: &ShowAgentActivity, window, cx| {
                this.open_hub_tab(hub::HubTab::Agents, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleAgentPip, window, cx| {
                this.toggle_agent_pip(window, cx);
            }))
            .map(|root| Self::on_chrome_actions(root, cx))
            .map(|root| Self::on_page_actions(root, cx))
            })
            .when(self.spaces_overview, |root| {
                root.on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_spaces_overview(window, cx);
                        this.focus_page(window, cx);
                        cx.stop_propagation();
                    } else if event.keystroke.key == "tab" {
                        let modifiers = event.keystroke.modifiers;
                        if !modifiers.control && !modifiers.platform && !modifiers.alt {
                            if modifiers.shift {
                                window.focus_prev(cx);
                            } else {
                                window.focus_next(cx);
                            }
                            cx.stop_propagation();
                        }
                    }
                }))
                .child(self.render_spaces_overview(window, cx))
            })
            .when(!self.spaces_overview, |root| {
                let page_container = div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(page)
                    .children(find_overlay)
                    .children(toast)
                    .children(self.render_notices(notices, &notice_holes, window))
                    .into_any_element();
                let main_area = if inset_island {
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .relative()
                        .pl(px(page_left))
                        .pt(px(if top_tabs {
                            top_tabs::TOP_TAB_ISLAND_GAP
                        } else {
                            MAIN_ISLAND_INSET
                        }))
                        .pr(px(MAIN_ISLAND_INSET))
                        .pb(px(MAIN_ISLAND_INSET))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .rounded(px(MAIN_ISLAND_RADIUS))
                                .overflow_hidden()
                                .bg(rgba(island_surface_bg()))
                                .border_1()
                                .border_color(rgba(main_island_border()))
                                .shadow(main_island_shadow())
                                .child(self.render_top_toolbar(fullscreen, top_tabs, cx))
                                .children(find_strip)
                                .child(
                                    div()
                                        .flex()
                                        .flex_1()
                                        .min_h_0()
                                        .when(is_split, |area| area.p(px(PAGE_GAP)))
                                        .child(page_container),
                                ),
                        )
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .relative()
                        .pl(px(page_left))
                        // An agent's window: the margin all round, with its
                        // strip in place of the one above.
                        .when(self.is_agent(), |area| area.p(px(PAGE_MARGIN)).pt_0())
                        // A first run's page has the whole window but a strip
                        // above it, in its own color, to drag the window by.
                        .when(onboarding, |area| {
                            area.pt(px(crate::style::ONBOARDING_STRIP)).child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .w_full()
                                    .h(px(crate::style::ONBOARDING_STRIP))
                                    .bg(rgba(crate::style::onboarding_ground()))
                                    .on_mouse_down(MouseButton::Left, window_drag_handle),
                            )
                        })
                        // Minimal draggable titlebar for dedicated agent windows only.
                        .children(self.render_agent_titlebar(cx))
                        .children(find_strip)
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_h_0()
                                .child(self.render_agent_page_frame(page_container)),
                        )
                };
                if top_tabs {
                    root.flex_col()
                        .child(self.render_top_tab_strip(fullscreen, cx))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_1()
                                .min_h_0()
                                .min_w_0()
                                .child(main_area)
                                .children(self.render_extension_panel(window, cx)),
                        )
                        .children(self.render_tab_menu(window, cx))
                } else {
                    root.child(main_area)
                        .children(self.render_extension_panel(window, cx))
                        // After the page, so it is on top of it while floating.
                        .children(sidebar)
                        // What the hole for a tab in hand shows around the tab: its own
                        // color, not the dark under the page. The tab is drawn where
                        // the pointer is now and the hole where it was a frame ago.
                        .children(in_hand.map(|(place, radius)| {
                            // Only where the hole is: over the sidebar it would trail
                            // the tab for all to see.
                            let place = place.intersect(&self.page_area());
                            div()
                                .absolute()
                                .left(place.origin.x)
                                .top(place.origin.y)
                                .w(place.size.width)
                                .h(place.size.height)
                                .rounded(radius)
                                .bg(rgba(self.space().theme.tint().0 << 8 | 0xff))
                        }))
                        .children((docked >= 1. || (floating && shown >= 1.)).then(|| {
                            self.render_sidebar_resize_handle(card, floating, cx)
                        }))
                }
            })
    }
}

/// Copies an SVG into the space icons folder, named by a hash of it, and
/// says the name.
fn save_space_icon(path: &std::path::Path) -> Result<String, String> {
    use sha2::{Digest as _, Sha256};
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_SPACE_ICON {
        return Err("it is bigger than 512 KB".into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "it is not an SVG".to_string())?;
    if !text.contains("<svg") {
        return Err("it is not an SVG".into());
    }
    let digest = Sha256::digest(&bytes);
    let hex: String = digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = format!("{hex}.svg");
    let dir = crate::prefs::profile_dir()
        .ok_or("no home folder")?
        .join(crate::assets::SPACE_ICON_DIR);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    crate::prefs::write_atomic(&dir.join(&name), &bytes).map_err(|error| error.to_string())?;
    Ok(name)
}

impl BrowserWindow {
    fn effective_space_adblock(&self, space_id: u64) -> bool {
        self.space_adblock
            .get(&space_id)
            .copied()
            .unwrap_or_else(|| crate::settings::current().adblock)
    }

    pub(crate) fn space_adblock_state(&self, space_id: u64, cx: &App) -> (bool, u64) {
        let enabled = self.effective_space_adblock(space_id);
        let blocked = self
            .spaces
            .iter()
            .find(|space| space.id == space_id)
            .map(|space| {
                space
                    .tabs
                    .iter()
                    .chain(space.favorites.iter())
                    .filter_map(|tab| tab.webview.as_ref())
                    .map(|webview| webview.read(cx).adblock_blocked_count())
                    .sum()
            })
            .unwrap_or(0);
        (enabled, blocked)
    }

    pub(crate) fn set_space_adblock(
        &mut self,
        space_id: u64,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.space_adblock.insert(space_id, enabled);
        if let Some(space) = self.spaces.iter().find(|space| space.id == space_id) {
            for tab in space.tabs.iter().chain(space.favorites.iter()) {
                if let Some(webview) = tab.webview.as_ref() {
                    webview.read(cx).set_adblock_enabled(enabled);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_global_adblock(&self, cx: &App) {
        let global_enabled = crate::settings::current().adblock;
        for space in &self.spaces {
            if self.space_adblock.contains_key(&space.id) {
                continue;
            }
            for tab in space.tabs.iter().chain(space.favorites.iter()) {
                if let Some(webview) = tab.webview.as_ref() {
                    webview.read(cx).set_adblock_enabled(global_enabled);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_space_icon_has_its_filled_art() {
        use gpui::AssetSource;
        for symbol in SPACE_SYMBOLS {
            let path = format!("icons/{}.svg", filled_symbol(symbol));
            assert!(path.ends_with("-filled.svg"), "{path}");
            let art = crate::assets::Assets.load(&path).unwrap();
            assert!(art.is_some_and(|art| art.starts_with(b"<svg")), "{path}");
        }
        // One that is not a space's own is left as it is.
        assert_eq!(filled_symbol("puzzle"), "puzzle");
    }

    #[test]
    fn reloads_arrow_goes_out_fast_and_comes_all_the_way_back() {
        assert!(nudge(0.).abs() < 1e-5 && nudge(1.).abs() < 1e-5);
        // All the way out a third of the way through, and never past it.
        assert!((nudge(0.32) - 1.).abs() < 1e-3);
        let steps: Vec<f32> = (0..=50).map(|step| nudge(step as f32 / 50.)).collect();
        assert!(steps.iter().all(|turned| (0. ..=1.).contains(turned)));
        // Further out a tenth of the way in than a tenth from the end.
        assert!(nudge(0.1) > nudge(0.9));
    }

    #[test]
    fn an_uploaded_icon_says_whether_it_keeps_its_colors() {
        assert_eq!(custom_icon("svg:0a1b.svg"), Some(("0a1b.svg", false)));
        assert_eq!(custom_icon("svg-color:0a1b.svg"), Some(("0a1b.svg", true)));
        assert_eq!(custom_icon("svg:../x.svg"), None);
        assert_eq!(custom_icon("home"), None);
        assert!(!is_symbol("svg-color:0a1b.svg"));
    }

    #[test]
    fn unpinned_tabs_append_downward_while_pinned_stay_grouped() {
        let mut space = Space {
            id: 1,
            name: "Work".into(),
            icon: String::new(),
            theme: crate::style::theme_preset(0),
            tabs: Vec::new(),
            favorites: Vec::new(),
            last_active: None,
            pins_collapsed: false,
            folders: Vec::new(),
            profile: None,
            control: None,
            delivered_unread: false,
        };
        space.insert_tab(Tab::unloaded(1, "https://a.test".into(), "A".into(), false));
        space.insert_tab(Tab::unloaded(2, "https://b.test".into(), "B".into(), false));
        space.insert_tab(Tab::unloaded(3, "https://c.test".into(), "C".into(), false));
        let ids: Vec<u64> = space.tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);

        space.insert_tab(Tab::unloaded(
            10,
            "https://p1.test".into(),
            "P1".into(),
            true,
        ));
        space.insert_tab(Tab::unloaded(
            11,
            "https://p2.test".into(),
            "P2".into(),
            true,
        ));
        space.insert_tab(Tab::unloaded(4, "https://d.test".into(), "D".into(), false));
        let ids: Vec<u64> = space.tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![10, 11, 1, 2, 3, 4]);
    }

    #[test]
    fn sidebar_resize_handle_stays_clear_of_page_webview() {
        for width in [SIDEBAR_MIN_WIDTH, SIDEBAR_WIDTH, SIDEBAR_MAX_WIDTH] {
            let (left, hit_width) = sidebar_resize_hit_span(0., width, false);
            assert!(left > 0. && left < width);
            assert!(hit_width >= 10.);
            assert!(left + hit_width <= width + SIDEBAR_DIVIDER_GAP);

            let (float_left, float_hit_width) = sidebar_resize_hit_span(0., width, true);
            assert!(float_left > 0. && float_left < width);
            assert_eq!(float_hit_width, SIDEBAR_RESIZE_INSIDE);
            assert_eq!(float_left + float_hit_width, width);
        }
    }

    #[test]
    fn sidebar_card_is_flush_with_window_edges() {
        let viewport_height = 900.;
        let width = SIDEBAR_WIDTH;

        assert_eq!(
            sidebar_card_rect(viewport_height, width, 1.),
            (0., 0., width, viewport_height)
        );
        assert_eq!(
            sidebar_card_rect(viewport_height, width, 0.),
            (-width, 0., width, viewport_height)
        );
        assert_eq!(
            sidebar_card_rect(viewport_height, width, 0.5),
            (-0.5 * width, 0., width, viewport_height)
        );
    }

    #[test]
    fn sidebar_toggle_position_matches_toolbar_and_sidebar() {
        assert_eq!(
            SIDEBAR_PAD_X + (TRAFFIC_LIGHTS_WIDTH - SIDEBAR_PAD_X),
            sidebar_toggle_left(false)
        );
        assert_eq!(SIDEBAR_PAD_X, sidebar_toggle_left(true));
    }

    #[test]
    fn inset_island_layout_and_corners() {
        assert_eq!(main_island_left(216., 0., true), MAIN_ISLAND_INSET);
        assert_eq!(main_island_left(216., 1., true), 216. + SIDEBAR_DIVIDER_GAP);
        assert_eq!(main_island_left(216., 0., false), 0.);

        assert_eq!(
            effective_traffic_lights_origin(true, false, false),
            (
                TRAFFIC_LIGHTS_ORIGIN.0 + MAIN_ISLAND_INSET,
                TRAFFIC_LIGHTS_ORIGIN.1 + MAIN_ISLAND_INSET
            )
        );
        assert_eq!(
            effective_traffic_lights_origin(true, true, false),
            TRAFFIC_LIGHTS_ORIGIN
        );
        assert_eq!(
            effective_traffic_lights_origin(true, false, true),
            TRAFFIC_LIGHTS_ORIGIN
        );
        assert_eq!(
            effective_traffic_lights_origin_for_layout(true, true, true, false),
            top_tabs::TOP_TRAFFIC_LIGHTS_ORIGIN
        );
        assert_eq!(
            effective_traffic_lights_origin_for_layout(true, true, false, false),
            top_tabs::TOP_TRAFFIC_LIGHTS_ORIGIN
        );
        assert_eq!(
            effective_traffic_lights_origin_for_layout(true, true, false, true),
            TRAFFIC_LIGHTS_ORIGIN
        );
        assert_eq!(
            effective_traffic_lights_origin_for_layout(true, false, false, false),
            (
                TRAFFIC_LIGHTS_ORIGIN.0 + MAIN_ISLAND_INSET,
                TRAFFIC_LIGHTS_ORIGIN.1 + MAIN_ISLAND_INSET
            )
        );

        assert_eq!(
            webview_corner_spec(true, false, false),
            (MAIN_ISLAND_RADIUS - 1., true)
        );
        assert_eq!(
            webview_corner_spec(true, false, true),
            (SPLIT_PANE_RADIUS, false)
        );
        assert_eq!(
            webview_corner_spec(false, true, false),
            (PAGE_RADIUS, false)
        );
        assert_eq!(webview_corner_spec(false, false, false), (0., false));
    }

    #[test]
    fn chrome_visibility_normal_and_page_fullscreen_states() {
        assert_eq!(
            chrome_visibility(false, false, false, false),
            ChromeVisibility {
                show_toolbar: true,
                allow_sidebar: true,
                hide_traffic_lights: false,
            }
        );
        assert_eq!(
            chrome_visibility(false, false, false, true),
            ChromeVisibility {
                show_toolbar: true,
                allow_sidebar: true,
                hide_traffic_lights: false,
            }
        );
        // Non-native page fullscreen hides toolbar, sidebar, and traffic lights together.
        assert_eq!(
            chrome_visibility(false, false, true, false),
            ChromeVisibility {
                show_toolbar: false,
                allow_sidebar: false,
                hide_traffic_lights: true,
            }
        );
        // Once macOS native fullscreen is active, AppKit owns the auto-hiding titlebar lights.
        assert_eq!(
            chrome_visibility(false, false, true, true),
            ChromeVisibility {
                show_toolbar: false,
                allow_sidebar: false,
                hide_traffic_lights: false,
            }
        );
        assert_eq!(
            chrome_visibility(true, false, false, false),
            ChromeVisibility {
                show_toolbar: false,
                allow_sidebar: false,
                hide_traffic_lights: true,
            }
        );
        assert_eq!(
            chrome_visibility(true, false, false, true),
            ChromeVisibility {
                show_toolbar: false,
                allow_sidebar: false,
                hide_traffic_lights: false,
            }
        );
        assert_eq!(
            chrome_visibility(false, true, false, false),
            ChromeVisibility {
                show_toolbar: false,
                allow_sidebar: false,
                hide_traffic_lights: false,
            }
        );
    }

    #[test]
    fn chrome_visibility_state_matrix_invariants() {
        for onboarding in [false, true] {
            for is_agent in [false, true] {
                for page_fullscreen in [false, true] {
                    for native_fullscreen in [false, true] {
                        let vis = chrome_visibility(
                            onboarding,
                            is_agent,
                            page_fullscreen,
                            native_fullscreen,
                        );
                        // AppKit fullscreen titlebar invariant.
                        if native_fullscreen {
                            assert!(
                                !vis.hide_traffic_lights,
                                "traffic lights must stay unhidden in native fullscreen: ({onboarding}, {is_agent}, {page_fullscreen}, {native_fullscreen})"
                            );
                        }
                        // Borderless non-agent windows outside native fullscreen never show traffic lights.
                        if !vis.show_toolbar && !is_agent && !native_fullscreen {
                            assert!(
                                vis.hide_traffic_lights,
                                "traffic lights must hide when toolbar is hidden outside native fullscreen: ({onboarding}, {is_agent}, {page_fullscreen}, {native_fullscreen})"
                            );
                        }
                        // Toolbar and sidebar visibility always stay in lockstep.
                        let normal = !onboarding && !is_agent && !page_fullscreen;
                        assert_eq!(vis.show_toolbar, normal);
                        assert_eq!(vis.allow_sidebar, normal);
                        // Page fullscreen always suppresses toolbar and sidebar.
                        if page_fullscreen {
                            assert!(!vis.show_toolbar);
                            assert!(!vis.allow_sidebar);
                            assert_eq!(vis.hide_traffic_lights, !native_fullscreen);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cap_closed_retains_most_recent_entries() {
        let mut closed: Vec<ClosedEntry> = (0..120)
            .map(|i| ClosedEntry {
                close_id: i as u64,
                url: format!("https://example.com/{i}"),
                title: format!("Tab {i}"),
            })
            .collect();
        cap_closed(&mut closed, CLOSED_KEPT);
        assert_eq!(closed.len(), CLOSED_KEPT);
        assert_eq!(closed.first().unwrap().url, "https://example.com/20");
        assert_eq!(closed.last().unwrap().url, "https://example.com/119");
    }

    fn make_closed_tab(close_id: u64, url: &str) -> ClosedTab {
        ClosedTab {
            close_id,
            tab: Tab::unloaded(close_id, url.to_string(), url.to_string(), false),
            space: 1,
            favorite: false,
            index: 0,
        }
    }

    #[test]
    fn reopen_closed_strips_matching_undo_entry_so_undo_does_not_duplicate() {
        let mut closed = vec![ClosedEntry {
            close_id: 1,
            url: "https://example.com/a".into(),
            title: "A".into(),
        }];
        let mut undo_closed = vec![UndoBatch {
            kind: UndoBatchKind::CloseTab,
            tabs: vec![make_closed_tab(1, "https://example.com/a")],
        }];

        let entry = closed.pop().unwrap();
        assert!(take_closed_tab_by_id(&mut undo_closed, entry.close_id).is_some());
        assert!(undo_closed.is_empty());
    }

    #[test]
    fn duplicate_url_close_ids_reopen_newest_and_undo_restores_older() {
        let mut closed = vec![
            ClosedEntry {
                close_id: 10,
                url: "https://example.com/same".into(),
                title: "Same 1".into(),
            },
            ClosedEntry {
                close_id: 11,
                url: "https://example.com/same".into(),
                title: "Same 2".into(),
            },
        ];
        let mut undo_closed = vec![
            UndoBatch {
                kind: UndoBatchKind::CloseTab,
                tabs: vec![make_closed_tab(10, "https://example.com/same")],
            },
            UndoBatch {
                kind: UndoBatchKind::CloseTab,
                tabs: vec![make_closed_tab(11, "https://example.com/same")],
            },
        ];

        // reopen_closed(0) pops newest (close_id 11).
        let reopened = closed.pop().unwrap();
        assert_eq!(reopened.close_id, 11);
        let removed = take_closed_tab_by_id(&mut undo_closed, reopened.close_id).unwrap();
        assert_eq!(removed.close_id, 11);

        // undo_close pops remaining batch (close_id 10) and removes it from closed.
        let batch = undo_closed.pop().unwrap();
        assert_eq!(batch.tabs.len(), 1);
        assert_eq!(batch.tabs[0].close_id, 10);
        let ids: Vec<u64> = batch.tabs.iter().map(|t| t.close_id).collect();
        remove_closed_ids(&mut closed, &ids);
        assert!(closed.is_empty());
    }

    #[test]
    fn clear_batch_reopen_one_leaves_only_remaining_for_undo() {
        let mut closed = vec![
            ClosedEntry {
                close_id: 20,
                url: "https://example.com/one".into(),
                title: "One".into(),
            },
            ClosedEntry {
                close_id: 21,
                url: "https://example.com/two".into(),
                title: "Two".into(),
            },
        ];
        let mut undo_closed = vec![UndoBatch {
            kind: UndoBatchKind::ClearUnpinned,
            tabs: vec![
                make_closed_tab(20, "https://example.com/one"),
                make_closed_tab(21, "https://example.com/two"),
            ],
        }];

        // reopen_closed(0) pops close_id 21.
        let reopened = closed.pop().unwrap();
        assert_eq!(reopened.close_id, 21);
        assert!(take_closed_tab_by_id(&mut undo_closed, reopened.close_id).is_some());

        // undo_close restores only close_id 20.
        let batch = undo_closed.pop().unwrap();
        assert_eq!(batch.kind, UndoBatchKind::ClearUnpinned);
        assert_eq!(batch.tabs.len(), 1);
        assert_eq!(batch.tabs[0].close_id, 20);
        let ids: Vec<u64> = batch.tabs.iter().map(|t| t.close_id).collect();
        remove_closed_ids(&mut closed, &ids);
        assert!(closed.is_empty());
    }

    #[test]
    fn undo_close_focus_policy_distinguishes_clear_from_single_close() {
        assert!(should_focus_restored_batch(UndoBatchKind::CloseTab, 1));
        assert!(!should_focus_restored_batch(UndoBatchKind::CloseTab, 2));
        assert!(!should_focus_restored_batch(
            UndoBatchKind::ClearUnpinned,
            1
        ));
        assert!(!should_focus_restored_batch(
            UndoBatchKind::ClearUnpinned,
            2
        ));
    }

    #[test]
    fn switching_to_top_tabs_clears_sidebar_transient_state() {
        let mut peeking = true;
        let mut peek_task = Some(());
        let mut sidebar_drag = Some(());

        // Staying in Sidebar leaves transient state untouched.
        assert!(!clear_sidebar_transient_for_layout(
            crate::settings::TabBarLayout::Sidebar,
            &mut peeking,
            &mut peek_task,
            &mut sidebar_drag,
        ));
        assert!(peeking);
        assert!(peek_task.is_some());
        assert!(sidebar_drag.is_some());

        // Switching to Top clears peeking, peek_task, and sidebar_drag.
        assert!(clear_sidebar_transient_for_layout(
            crate::settings::TabBarLayout::Top,
            &mut peeking,
            &mut peek_task,
            &mut sidebar_drag,
        ));
        assert!(!peeking);
        assert!(peek_task.is_none());
        assert!(sidebar_drag.is_none());
    }

    #[test]
    fn bounded_url_set_evicts_oldest_in_fifo_order() {
        let mut urls = BoundedUrlSet::default();
        for i in 0..(RECENT_CLEARED_URLS_CAP + 10) {
            urls.insert(format!("https://example.com/{i}"), RECENT_CLEARED_URLS_CAP);
        }
        assert_eq!(urls.len(), RECENT_CLEARED_URLS_CAP);
        assert!(!urls.contains("https://example.com/0"));
        assert!(!urls.contains("https://example.com/9"));
        assert!(urls.contains("https://example.com/10"));
        assert!(urls.contains(&format!(
            "https://example.com/{}",
            RECENT_CLEARED_URLS_CAP + 9
        )));

        // Re-inserting an existing URL does not evict anything.
        urls.insert("https://example.com/10".into(), RECENT_CLEARED_URLS_CAP);
        assert_eq!(urls.len(), RECENT_CLEARED_URLS_CAP);
        assert!(urls.contains("https://example.com/10"));

        // Removing frees a slot cleanly.
        urls.remove("https://example.com/10");
        assert!(!urls.contains("https://example.com/10"));
        assert_eq!(urls.len(), RECENT_CLEARED_URLS_CAP - 1);
    }

    #[test]
    fn cmd9_last_sidebar_tab_handles_collapsed_folders_and_splits() {
        let mut space = Space::new(1, "Work", "", crate::style::theme_preset(0));
        space.folders.push(folders::Folder {
            id: 100,
            parent: None,
            name: "Collapsed".into(),
            collapsed: true,
        });
        let mut pinned_in_folder_1 = Tab::unloaded(1, "https://p1.test".into(), "P1".into(), true);
        pinned_in_folder_1.folder = Some(100);
        let mut pinned_in_folder_2 = Tab::unloaded(2, "https://p2.test".into(), "P2".into(), true);
        pinned_in_folder_2.folder = Some(100);
        space.tabs = vec![
            pinned_in_folder_1,
            pinned_in_folder_2,
            Tab::unloaded(3, "https://p3.test".into(), "P3".into(), true),
            Tab::unloaded(4, "https://t1.test".into(), "T1".into(), false),
            Tab::unloaded(5, "https://t2.test".into(), "T2".into(), false),
            Tab::unloaded(6, "https://t3.test".into(), "T3".into(), false),
        ];

        // Pair (4, 5) shares one sidebar row (5 is guest), and tabs 1..=2 are
        // inside a collapsed folder: tabs.len() == 6 while sidebar_order is shorter.
        let mut splits = split::Splits::default();
        splits.join(4, 5);
        let compute_order = |space: &Space, splits: &split::Splits, active: Option<u64>| {
            let mut order = space
                .tree()
                .flatten(|id| active == Some(id), space.pins_collapsed);
            order.extend(space.tabs[space.pinned_count()..].iter().map(|tab| tab.id));
            order.retain(|id| !splits.is_guest(*id));
            order
        };

        let order = compute_order(&space, &splits, Some(4));
        assert_eq!(order, vec![3, 4, 6]);
        // Indexing by `tabs.len() - 1` (5) would be out of bounds on `order`;
        // `order.last().copied()` lands directly on the last visible tab (6).
        assert_eq!(order.get(space.tabs.len().saturating_sub(1)), None);
        assert_eq!(order.last().copied(), Some(6));

        // Even with all pinned tabs collapsed too, Cmd+9 still targets the last visible tab.
        space.pins_collapsed = true;
        let order_folded = compute_order(&space, &splits, Some(4));
        assert_eq!(order_folded, vec![4, 6]);
        assert_eq!(order_folded.last().copied(), Some(6));
    }

    #[test]
    fn private_recent_candidates_excludes_archive_and_history() {
        let closed = vec![ClosedEntry {
            close_id: 0,
            url: "https://private-session.test/page".to_string(),
            title: "Private Tab".to_string(),
        }];
        let archived = vec![(
            "https://archived.test/item".to_string(),
            "Archived Item".to_string(),
        )];
        let history = vec![(
            "https://regular-history.test/visit".to_string(),
            "Regular Visit".to_string(),
        )];

        let mut private_seen = HashSet::new();
        let private_results = collect_recent_candidates_from_sources(
            true,
            &closed,
            archived.clone(),
            history.clone(),
            &mut private_seen,
            &BoundedUrlSet::default(),
            None,
            10,
        );
        assert_eq!(
            private_results,
            vec![(
                "https://private-session.test/page".to_string(),
                "Private Tab".to_string(),
            )]
        );

        let mut normal_seen = HashSet::new();
        let normal_results = collect_recent_candidates_from_sources(
            false,
            &closed,
            archived,
            history,
            &mut normal_seen,
            &BoundedUrlSet::default(),
            None,
            10,
        );
        assert_eq!(normal_results.len(), 3);
    }

    #[test]
    fn new_tab_url_matches_only_exact_sentinel() {
        assert!(is_new_tab_url(NEW_TAB_URL));
        assert!(!is_new_tab_url("orbit://newtab/"));
        assert!(!is_new_tab_url("https://example.com"));
        assert!(!is_new_tab_url(""));
    }

    #[test]
    fn new_tab_title_and_label_hide_raw_sentinel() {
        let tab = Tab::unloaded(1, NEW_TAB_URL.to_string(), String::new(), false);
        assert!(tab.webview.is_none());
        assert!(is_new_tab_url(&tab.url));
        assert_eq!(tab.name, None);
    }

    #[test]
    fn navigate_new_tab_preserves_pinned_and_favorite_url() {
        // Pinned blank NTP keeps tab.url == NEW_TAB_URL and stages target in resume_url.
        let mut pinned = Tab::unloaded(1, NEW_TAB_URL.to_string(), String::new(), true);
        assert!(apply_new_tab_navigation(
            &mut pinned,
            "https://example.com".to_string(),
            false
        ));
        assert_eq!(pinned.url, NEW_TAB_URL);
        assert_eq!(pinned.resume_url.as_deref(), Some("https://example.com"));
        // Unloading clears resume_url and restores the blank NTP sentinel.
        pinned.resume_url = None;
        assert_eq!(pinned.url, NEW_TAB_URL);

        // Favorite blank NTP behaves the same way even if tab.pinned is false.
        let mut favorite = Tab::unloaded(2, NEW_TAB_URL.to_string(), String::new(), false);
        assert!(apply_new_tab_navigation(
            &mut favorite,
            "https://rust-lang.org".to_string(),
            true
        ));
        assert_eq!(favorite.url, NEW_TAB_URL);
        assert_eq!(
            favorite.resume_url.as_deref(),
            Some("https://rust-lang.org")
        );

        // Already-navigated NTP tab is not overwritten.
        assert!(!apply_new_tab_navigation(
            &mut favorite,
            "https://other.test".to_string(),
            true
        ));
        assert_eq!(
            favorite.resume_url.as_deref(),
            Some("https://rust-lang.org")
        );

        // Unpinned Today blank NTP updates tab.url directly and clears title.
        let mut today = Tab::unloaded(3, NEW_TAB_URL.to_string(), "Old".to_string(), false);
        assert!(apply_new_tab_navigation(
            &mut today,
            "https://docs.rs".to_string(),
            false
        ));
        assert_eq!(today.url, "https://docs.rs");
        assert_eq!(today.title, "");
        assert_eq!(today.resume_url, None);
    }

    #[test]
    fn toast_placement_covers_all_layout_modes() {
        assert_eq!(toast_placement(false, false, false), ToastPlacement::None);
        assert_eq!(toast_placement(false, true, false), ToastPlacement::None);
        assert_eq!(toast_placement(false, true, true), ToastPlacement::None);
        assert_eq!(toast_placement(false, false, true), ToastPlacement::None);
        assert_eq!(
            toast_placement(true, false, false),
            ToastPlacement::Floating
        );
        assert_eq!(toast_placement(true, false, true), ToastPlacement::Floating);
        assert_eq!(toast_placement(true, true, false), ToastPlacement::Sidebar);
        assert_eq!(toast_placement(true, true, true), ToastPlacement::TopStrip);
    }

    #[test]
    fn webview_hides_when_crashed_or_in_spaces_overview() {
        assert!(!webview_should_be_hidden(false, false));
        assert!(webview_should_be_hidden(true, false));
        assert!(webview_should_be_hidden(false, true));
        assert!(webview_should_be_hidden(true, true));
    }

    #[test]
    fn delete_space_confirm_detail_covers_tabs_and_favorites() {
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(delete_space_confirm_detail(0, 0), "It has no tabs.");
            assert_eq!(
                delete_space_confirm_detail(1, 0),
                "Its tab will be closed. ⌘⇧T reopens it."
            );
            assert_eq!(
                delete_space_confirm_detail(3, 0),
                "Its 3 tabs will be closed. ⌘⇧T reopens them."
            );
            assert_eq!(
                delete_space_confirm_detail(0, 1),
                "Its favorite tab will be closed. ⌘⇧T reopens it."
            );
            assert_eq!(
                delete_space_confirm_detail(0, 2),
                "Its 2 favorite tabs will be closed. ⌘⇧T reopens them."
            );
            assert_eq!(
                delete_space_confirm_detail(2, 1),
                "Its 2 tabs and 1 favorite tab will be closed. ⌘⇧T reopens them."
            );
            assert_eq!(
                delete_space_confirm_detail(1, 3),
                "Its 1 tab and 3 favorite tabs will be closed. ⌘⇧T reopens them."
            );
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            assert_eq!(delete_space_confirm_detail(0, 0), "其中没有标签页。");
            assert_eq!(
                delete_space_confirm_detail(1, 0),
                "其中的标签页将被关闭。按 ⌘⇧T 可重新打开。"
            );
            assert_eq!(
                delete_space_confirm_detail(2, 0),
                "其中的 2 个标签页将被关闭。按 ⌘⇧T 可重新打开。"
            );
            assert_eq!(
                delete_space_confirm_detail(0, 1),
                "其中的收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。"
            );
            assert_eq!(
                delete_space_confirm_detail(0, 2),
                "其中的 2 个收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。"
            );
            assert_eq!(
                delete_space_confirm_detail(2, 3),
                "其中的 2 个标签页和 3 个收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。"
            );
        });
    }

    #[test]
    fn unapproved_page_keys_filters_only_already_approved_pairs() {
        let mut approved = HashSet::new();
        approved.insert((1, 100));
        approved.insert((2, 200));

        // All approved -> empty.
        assert!(unapproved_page_keys(&[(1, 100), (2, 200)], &approved).is_empty());

        // Newly moved tab (regular/pinned/favorite) is included.
        assert_eq!(
            unapproved_page_keys(&[(1, 100), (2, 200), (3, 300)], &approved),
            vec![(3, 300)]
        );

        // Replaced webview entity on same tab_id is re-asked.
        assert_eq!(
            unapproved_page_keys(&[(1, 100), (2, 201), (3, 300)], &approved),
            vec![(2, 201), (3, 300)]
        );
    }

    #[test]
    fn resolve_clear_unpinned_focus_restores_origin_or_falls_back() {
        // Prompt-activated A is removed; focus returns to original active B.
        assert_eq!(resolve_clear_unpinned_focus(Some(2), &[1, 2, 3]), Some(2));

        // Multiple prompted tabs removed; original active B still wins.
        assert_eq!(resolve_clear_unpinned_focus(Some(5), &[5]), Some(5));

        // Missing origin_active falls back to first remaining tab/favorite.
        assert_eq!(resolve_clear_unpinned_focus(Some(9), &[10, 11]), Some(10));
        assert_eq!(resolve_clear_unpinned_focus(None, &[10, 11]), Some(10));
        assert_eq!(resolve_clear_unpinned_focus(None, &[]), None);
    }
}

fn unapproved_page_keys<K: std::marker::Copy + Eq + std::hash::Hash>(
    pages: &[(u64, K)],
    approved: &HashSet<(u64, K)>,
) -> Vec<(u64, K)> {
    pages
        .iter()
        .copied()
        .filter(|key| !approved.contains(key))
        .collect()
}

fn resolve_clear_unpinned_focus(origin_active: Option<u64>, remaining_ids: &[u64]) -> Option<u64> {
    if let Some(origin) = origin_active {
        if remaining_ids.contains(&origin) {
            return Some(origin);
        }
    }
    remaining_ids.first().copied()
}

fn webview_should_be_hidden(crashed: bool, spaces_overview: bool) -> bool {
    crashed || spaces_overview
}

fn delete_space_confirm_detail(tabs: usize, favorites: usize) -> String {
    match (tabs, favorites) {
        (0, 0) => t("其中没有标签页。", "It has no tabs.").to_string(),
        (1, 0) => t(
            "其中的标签页将被关闭。按 ⌘⇧T 可重新打开。",
            "Its tab will be closed. ⌘⇧T reopens it.",
        )
        .to_string(),
        (tab_count, 0) => tf(
            || format!("其中的 {tab_count} 个标签页将被关闭。按 ⌘⇧T 可重新打开。"),
            || format!("Its {tab_count} tabs will be closed. ⌘⇧T reopens them."),
        ),
        (0, 1) => t(
            "其中的收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。",
            "Its favorite tab will be closed. ⌘⇧T reopens it.",
        )
        .to_string(),
        (0, fav_count) => tf(
            || format!("其中的 {fav_count} 个收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。"),
            || format!("Its {fav_count} favorite tabs will be closed. ⌘⇧T reopens them."),
        ),
        (tab_count, fav_count) => {
            let tab_noun = if tab_count == 1 { "tab" } else { "tabs" };
            let fav_noun = if fav_count == 1 {
                "favorite tab"
            } else {
                "favorite tabs"
            };
            tf(
                || {
                    format!("其中的 {tab_count} 个标签页和 {fav_count} 个收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。")
                },
                || {
                    format!("Its {tab_count} {tab_noun} and {fav_count} {fav_noun} will be closed. ⌘⇧T reopens them.")
                },
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_recent_candidates_from_sources(
    is_private: bool,
    closed: &[ClosedEntry],
    archived: Vec<(String, String)>,
    history: Vec<(String, String)>,
    seen_urls: &mut HashSet<String>,
    cleared_urls: &BoundedUrlSet,
    filter_query: Option<&str>,
    limit: usize,
) -> Vec<(String, String)> {
    let mut records: Vec<(String, String)> = Vec::new();
    let mut push_record = |url: String, title: String| {
        if records.len() >= limit || url.is_empty() {
            return;
        }
        if cleared_urls.contains(&url) || !seen_urls.insert(url.clone()) {
            return;
        }
        let display_title = if title.trim().is_empty() {
            display_host(&url)
        } else {
            title
        };
        let matches = match filter_query {
            Some(query) => {
                display_title.to_lowercase().contains(query) || url.to_lowercase().contains(query)
            }
            None => true,
        };
        if matches {
            records.push((url, display_title));
        }
    };

    for entry in closed.iter().rev() {
        push_record(entry.url.clone(), entry.title.clone());
    }
    if !is_private {
        for (url, title) in archived {
            push_record(url, title);
        }
        for (url, title) in history {
            push_record(url, title);
        }
    }
    records
}
