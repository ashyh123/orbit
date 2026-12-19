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
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::Pixels;
use gpui::{
    canvas, div, linear_color_stop, linear_gradient, point, prelude::*, px, relative, rgb, rgba,
    size, Animation, AnimationExt, AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle,
    Div, DragMoveEvent, ElementId, Entity, FocusHandle, Focusable, FontWeight, HighlightStyle,
    ImageSource, InteractiveElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    RenderImage, Role, ScrollWheelEvent, SharedString, Stateful, StyledText, Subscription, Task,
    TouchPhase, Window, WindowHandle,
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
mod closed_tabs;
mod downloads_ui;
mod engines;
mod extensions;
mod external;
mod find_bar;
mod folders;
mod fullscreen;
mod hint_mode;
mod hub;
mod idle;
mod import;
mod leaving;
pub(crate) use leaving::LeaveChecks;
mod links;
mod little;
mod meeting;
mod menus;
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
mod sidebar;
mod site_info;
mod space_dialog;
mod space_preview;
mod spaces;
mod spaces_overview;
mod split;
mod tabdrag;
mod tabs;
mod toolbar;
mod top_tabs;
mod ui_review;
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
    set_deferred_restore, take_deferred_restore,
};
pub(crate) use settings_window::SettingsWindow;

#[cfg(test)]
mod tests;

use closed_tabs::{
    drop_image_deferred, BoundedUrlSet, ClosedEntry, ClosedTab, ClosedTabs, UndoBatchKind,
    RECENT_CLEARED_URLS_CAP,
};
#[cfg(test)]
use closed_tabs::{resolve_clear_unpinned_focus, CLOSED_KEPT};
use find_bar::{browser_field, FieldKey, FindBar};
use menus::{menu_item, MenuAndEditState};
#[cfg(test)]
use sidebar::{
    clear_sidebar_transient_for_layout, collect_recent_candidates_from_sources,
    sidebar_resize_hit_span,
};
use sidebar::{
    ease_out_cubic, ease_peek_in, sidebar_card_rect, sidebar_toggle_left, SidebarLayout,
    SidebarSlide, SidebarState, FLOATING_SIDEBAR_PAGE_OPACITY, FLOATING_SIDEBAR_RADIUS,
    PAGE_MARGIN, PAGE_MIN_WIDTH, PAGE_RADIUS, PEEK_SLIDE_IN, SIDEBAR_DIVIDER_GAP,
    SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, SIDEBAR_PAD_X, TAB_MENU_WIDTH,
};
use spaces::{
    custom_icon, eased_since, is_symbol, perf_frame, save_space_icon, Space, SpaceMotion, Swipe,
    CUSTOM_ICON, CUSTOM_ICON_IN_COLOR, SPACE_ICONS, SPACE_SWITCH, SPACE_SYMBOLS,
};
#[cfg(test)]
use spaces::{delete_space_confirm_detail, filled_symbol};
use tabs::{DraggedTab, DropSlot, DRAGGED_TAB_RADIUS, DRAGGED_TAB_SIZE};
#[cfg(test)]
use toolbar::{
    chrome_visibility, effective_traffic_lights_origin, nudge, ChromeVisibility, SPLIT_PANE_RADIUS,
};
use toolbar::{
    effective_traffic_lights_origin_for_layout, main_island_left, toolbar_popup_top,
    webview_corner_spec, MAIN_ISLAND_INSET, MAIN_ISLAND_RADIUS, PAGE_GAP, SIDEBAR_RESIZE_INSIDE,
    TOOLBAR_BUTTON_GAP, TOOLBAR_BUTTON_SIZE, TOOLBAR_RIGHT_INSET,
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
    /// The `Webview::favicon_version` last synced into `favicon`.
    favicon_version: u64,
    /// Where a pinned tab had got to when it went to sleep. `url` stays where
    /// it was pinned.
    resume_url: Option<String>,
    /// Incremented on the first edit after a leave probe (or document load).
    edit_epoch: u64,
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
            favicon_version: 0,
            resume_url: None,
            edit_epoch: 0,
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
            favicon_version: 0,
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

/// Cached thumbnails and capture state for the full-window Spaces Overview.
struct PreviewState {
    /// Cached real-page thumbnails per Space ID, only populated while Spaces Overview is open.
    space_previews: HashMap<u64, Arc<RenderImage>>,
    /// Compressed JPEG previews for ephemeral (private / non-persisted Agent) Spaces.
    ephemeral_space_preview_jpegs: HashMap<u64, Vec<u8>>,
    /// Last captured (url, timestamp) per Space ID to rate-limit background captures.
    preview_captured_at: HashMap<u64, (String, Instant)>,
    /// True while awaiting the brief pre-hide capture before opening Spaces Overview.
    overview_opening: bool,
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
    /// Closed tabs (Cmd-Shift-T menu) and undo stack (Cmd-Z).
    closed_history: ClosedTabs<Tab>,
    next_id: u64,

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
    /// Right-click menus and inline rename inputs/focus handles.
    menus: MenuAndEditState,
    /// The tab row under the pointer.
    hovered_tab: Option<u64>,
    /// In-progress space switch and sidebar swipe transition state.
    space_motion: SpaceMotion,
    /// Sidebar visibility, peeking, width, slides, filter, and recent footer.
    sidebar: SidebarState,
    /// Scroll handle for the horizontal top tab strip.
    top_tabs_scroll: gpui::ScrollHandle,
    /// One-shot flag to scroll the top tab strip to the active tab on the next render.
    scroll_active_top_tab: Cell<bool>,

    traffic_lights_hidden: bool,
    /// Last applied macOS traffic light origin `(x, y)`.
    traffic_lights_origin: (f32, f32),
    /// Current width of the right-side extension panel, persisted in prefs.
    pub(in crate::browser) extension_panel_width: f32,
    /// While the extension panel's left edge is being dragged: `(start_x, start_width)`.
    pub(in crate::browser) extension_panel_drag: Option<(f32, f32)>,
    /// Whether the right-side extension panel is temporarily collapsed to a slim rail.
    pub(in crate::browser) extension_panel_collapsed: bool,
    /// The tab being dragged in the sidebar, shown faded in its new place.
    dragging_tab: Option<u64>,
    toast: Option<SharedString>,
    /// Bumped per toast, so an old toast's timer cannot hide a newer one.
    toast_generation: u64,
    /// Calls in progress, and the one shown in the sidebar.
    calls: meeting::Calls,
    /// Cached GPUI window ID for non-reentrant window lookups (e.g. inside `cx.defer`).
    window_id: Option<gpui::WindowId>,
    /// Floating Agent PiP monitor window, and the space id it tracks.
    agent_pip: Option<(u64, WindowHandle<agent_pip::AgentPipWindow>)>,
    /// Floating Dynamic Island pill hovering over the top-center while an Agent works in the background.
    agent_island: Option<WindowHandle<agent_island::AgentIslandWindow>>,
    agent_island_opening: bool,
    /// Cached native parent window reference for floating overlays.
    parent_window_ref: Option<crate::window_chrome::ParentWindowRef>,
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
    /// Background agent handoff notices dismissed for `(space_id -> handoff_seq)`.
    dismissed_handoffs: HashMap<u64, u64>,
    /// Pages that want to go somewhere, or take up more room.
    links: links::Links,
    /// The article reader mode is waiting for.
    reader: Option<pages::ReaderRequest>,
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
    overview_nav: spaces_overview::OverviewNavigation,
    /// Cached real-page thumbnails and capture state for Spaces Overview.
    previews: PreviewState,
    /// Laid-out window bounds of the top toolbar address pill, updated each
    /// render so `Cmd-L` / clicking the address bar anchors in place over it.
    address_bar_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Last non-agent user space viewed in this window, so closing or toggling
    /// out of an ephemeral Agent Space returns smoothly to it.
    last_user_space: Option<u64>,
    /// Per-Space adblock overrides (`None`/absent falls back to `Settings.adblock`).
    space_adblock: HashMap<u64, bool>,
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

    /// Popups intercept input before the window underneath them.
    pub(crate) fn review_overlay(&self) -> Option<(&'static str, gpui::AnyWindowHandle)> {
        if let Some(dialog) = &self.space_dialog {
            return Some(("space_dialog", dialog.window.into()));
        }
        if let Some((handle, _)) = &self.command_bar {
            return Some(("command_bar", (*handle).into()));
        }
        if let Some((handle, _)) = &self.page_ui.hub {
            return Some(("hub", (*handle).into()));
        }
        if let Some((handle, _)) = &self.page_ui.site_info {
            return Some(("site_info", (*handle).into()));
        }
        self.page_ui
            .extensions_popover
            .as_ref()
            .map(|(handle, _)| ("extensions", (*handle).into()))
    }

    pub(crate) fn review_focus(&self, window: &Window, cx: &App) -> &'static str {
        if self.root_focus.is_focused(window) {
            "browser"
        } else if self
            .active_tab()
            .and_then(|tab| tab.webview.as_ref())
            .is_some_and(|page| page.read(cx).focus_handle(cx).is_focused(window))
        {
            "page"
        } else {
            "control"
        }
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
            hovered_tab: None,
            active: None,
            recent: Vec::new(),
            closed_history: ClosedTabs::default(),
            next_id: 0,
            command_bar: None,
            leaving_command_bar: None,
            address_hidden: false,
            find: None,
            find_focus: cx.focus_handle(),
            root_focus: cx.focus_handle(),
            menus: MenuAndEditState {
                tab_menu: None,
                tab_menu_focus: cx.focus_handle(),
                tab_menu_bounds: Rc::new(Cell::new(None)),
                folder_menu: None,
                folder_edit: None,
                folder_edit_focus: cx.focus_handle(),
                tab_edit: None,
                tab_edit_focus: cx.focus_handle(),
            },
            space_motion: SpaceMotion {
                space_switch: None,
                swipe: None,
                swipe_release: None,
                space_switcher_scroll: gpui::ScrollHandle::new(),
            },
            sidebar: SidebarState {
                show_sidebar: true,
                peeking: false,
                peek_task: None,
                sidebar_width: crate::prefs::sidebar_width()
                    .unwrap_or(SIDEBAR_WIDTH)
                    .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH),
                visible_sidebar_width: SIDEBAR_WIDTH,
                sidebar_drag: None,
                sidebar_slide: None,
                dock_slide: None,
                held_page: None,
                sidebar_filter_input: None,
                sidebar_filter: String::new(),
                sidebar_filter_focus: cx.focus_handle(),
                recent_open: false,
                recent_cleared_urls: BoundedUrlSet::default(),
                task_slot_expanded: true,
                task_history_open: false,
            },
            top_tabs_scroll: gpui::ScrollHandle::new(),
            scroll_active_top_tab: Cell::new(false),
            extension_panel_width: crate::prefs::extension_panel_width()
                .unwrap_or(extensions::PANEL_DEFAULT_WIDTH)
                .clamp(extensions::PANEL_MIN_WIDTH, extensions::PANEL_MAX_WIDTH),
            extension_panel_drag: None,
            extension_panel_collapsed: false,
            dragging_tab: None,
            traffic_lights_hidden: false,
            traffic_lights_origin: TRAFFIC_LIGHTS_ORIGIN,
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
            dismissed_handoffs: HashMap::new(),
            links: Default::default(),
            reader: None,
            floated: HashSet::new(),
            waiting_for_profile: None,
            reload_in_profile: None,
            profile_extensions: HashMap::new(),
            spaces_overview: false,
            overview_nav: Default::default(),
            previews: PreviewState {
                space_previews: HashMap::new(),
                ephemeral_space_preview_jpegs: HashMap::new(),
                preview_captured_at: HashMap::new(),
                overview_opening: false,
            },
            address_bar_bounds: Rc::new(Cell::new(Bounds::default())),
            last_user_space: None,
            space_adblock: HashMap::new(),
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
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.wake_visible_panes(cx);
            }
            cx.defer(pages::sync_history_menu);
        })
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

    fn wake_visible_panes(&self, cx: &App) {
        let visible = self.visible_pane_ids();
        for tab in self.tabs_in_view() {
            if visible.contains(&tab.id) {
                if let Some(webview) = &tab.webview {
                    webview.read(cx).wake_from_background();
                }
            }
        }
    }

    /// Cmd-T opens the command bar empty, for a new tab. Cmd-L, or a click on
    /// the address, opens it on the current URL, selected so typing replaces
    /// it.
    fn open_command_bar(&mut self, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_context_menus();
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
            self.sidebar.dock_slide = None;
        }
        if sliding {
            log::trace!(target: "perf", "slide frame {shown:.3}");
            window.request_animation_frame();
            // Hold the page at its size with the sidebar hidden, the largest
            // it gets: the whole window.
            if self.sidebar.held_page.is_none() {
                if let Some(webview) = self.active_webview().filter(|w| w.read(cx).is_windowed()) {
                    webview.read(cx).hold_size(Some(window.viewport_size()));
                    self.sidebar.held_page = Some(webview);
                }
            }
        } else {
            self.sidebar.sidebar_slide = None;
            if let Some(webview) = self.sidebar.held_page.take() {
                webview.read(cx).hold_size(None);
            }
        }
        // A space switch, or a swipe springing back, redraws every frame
        // until it settles.
        let switching = self
            .space_motion
            .space_switch
            .as_ref()
            .is_some_and(|switch| eased_since(switch.start, SPACE_SWITCH).is_some());
        let releasing = self
            .space_motion
            .swipe_release
            .as_ref()
            .is_some_and(|release| eased_since(release.start, SPACE_SWITCH).is_some());
        if switching {
            if let Some(switch) = self.space_motion.space_switch.as_mut() {
                switch.pacing.on_frame(Instant::now());
            }
        }
        if switching || releasing {
            window.request_animation_frame();
        }
        if switching || releasing || self.space_motion.swipe.is_some() {
            perf_frame(if switching { "switch" } else { "swipe" });
        }
        if !switching && self.space_motion.space_switch.is_some() {
            self.finish_space_switch(false);
        }
        if !releasing {
            self.space_motion.swipe_release = None;
        }
        self.sync_agent_island(window, cx);

        // The sidebar slides out from under the window's left edge: a clipping
        // frame grows to full width while the sidebar inside moves with it.
        // Kept open, the page moves aside for it; peeking, it floats over the
        // page like a sheet.
        let fullscreen = window.is_fullscreen();
        let chrome = self.chrome_visibility(fullscreen);
        self.sidebar.visible_sidebar_width = self
            .sidebar
            .sidebar_width
            .min(Self::sidebar_max_width(window));
        let sidebar_width = self.sidebar.visible_sidebar_width;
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
        let inset_island = chrome.show_toolbar;
        let sidebar_layout = if fullscreen {
            SidebarLayout::Fullscreen
        } else if inset_island && !self.sidebar.show_sidebar {
            SidebarLayout::Peeking
        } else {
            SidebarLayout::Window
        };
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
                .child(self.render_sidebar(sidebar_layout, window, cx))
        });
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
            self.sidebar.show_sidebar,
            fullscreen,
        );
        if !hide_traffic_lights
            && (hide_changed || self.traffic_lights_origin != desired_lights_origin)
        {
            self.traffic_lights_origin = desired_lights_origin;
            window.set_traffic_light_position(point(
                px(desired_lights_origin.0),
                px(desired_lights_origin.1),
            ));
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
                self.render_agent_handoff_notice(cx),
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
        if !top_tabs || self.menus.tab_menu.is_none() {
            self.menus.tab_menu_bounds.set(None);
        } else if let Some(bounds) = self.menus.tab_menu_bounds.get() {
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
                        this.sidebar.show_sidebar,
                        this.sidebar.peeking,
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
                if let Some(grab) = this.sidebar.sidebar_drag {
                    this.sidebar.sidebar_width = (f32::from(event.position.x) - grab)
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
            .on_action(|_: &CloseWindow, window, cx| {
                crate::close_window(window, cx);
            })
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
            .when(
                !self.spaces_overview
                    && (self.menus.tab_menu.is_some() || self.menus.folder_menu.is_some()),
                |root| {
                    root.on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" && this.dismiss_context_menus() {
                            this.focus_page(window, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                },
            )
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

fn webview_should_be_hidden(crashed: bool, spaces_overview: bool) -> bool {
    crashed || spaces_overview
}
