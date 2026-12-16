//! State shared between CEF's callbacks and gpui's rendering.
//!
//! CEF runs with `external_message_pump` and a single-threaded message loop, so
//! `RenderHandler` and friends are called on the same main thread as gpui.
//! `Rc<RefCell<_>>` is therefore enough — and in fact preferable, since
//! `CVPixelBuffer` is not `Send`.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    sync::{Arc, Mutex},
};

use cef::{Browser, BrowserHost, ImplBrowser, Rect};
use gpui::{px, size, Bounds, CursorStyle, Pixels, RenderImage, Size};

const CONSOLE_LOG_CAPACITY: usize = 200;
const MENU_BAR_INSET: i32 = 25;

/// Copyable, comparable mirror of [`cef::Rect`] for `Cell` storage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ScreenRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl From<Rect> for ScreenRect {
    fn from(r: Rect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}

impl From<ScreenRect> for Rect {
    fn from(r: ScreenRect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}

const DEFAULT_DISPLAY_RECT: ScreenRect = ScreenRect {
    x: 0,
    y: 0,
    width: 1440,
    height: 900,
};
const DEFAULT_DISPLAY_AVAIL_RECT: ScreenRect = ScreenRect {
    x: 0,
    y: 25,
    width: 1440,
    height: 875,
};

thread_local! {
    /// See `Runtime::reserve_shortcuts`.
    static EVERY_PAGE_SHORTCUTS: RefCell<Vec<gpui::Keystroke>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn set_every_page_shortcuts(shortcuts: Vec<gpui::Keystroke>) {
    EVERY_PAGE_SHORTCUTS.with(|every_page| *every_page.borrow_mut() = shortcuts);
}

thread_local! {
    /// See `Runtime::reserve_until_typing`.
    static UNTIL_TYPING_SHORTCUTS: RefCell<Vec<gpui::Keystroke>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn set_until_typing_shortcuts(shortcuts: Vec<gpui::Keystroke>) {
    UNTIL_TYPING_SHORTCUTS.with(|until_typing| *until_typing.borrow_mut() = shortcuts);
}

pub(crate) fn has_until_typing_shortcuts() -> bool {
    UNTIL_TYPING_SHORTCUTS.with(|until_typing| !until_typing.borrow().is_empty())
}

/// A key went to a field on a page: the keys held back until then are the
/// page's again.
pub(crate) fn typed_into_a_page() {
    set_until_typing_shortcuts(Vec::new());
}

/// The most recent frame handed over by CEF.
pub(crate) enum Frame {
    /// From `on_accelerated_paint`: a GPU texture referenced in place.
    #[cfg(target_os = "macos")]
    Accelerated(core_video::pixel_buffer::CVPixelBuffer),
    /// From `on_paint`: BGRA pixels copied on the CPU.
    Cpu(Arc<RenderImage>),
}

/// One layer's worth of frame bookkeeping. CEF paints the page and any popup
/// (a `<select>` dropdown, say) as separate layers, and each needs the same
/// "latest frame plus the texture gpui should now release" handling.
#[derive(Default)]
struct FrameSlot {
    frame: RefCell<Option<Frame>>,
    stale_cpu: RefCell<Vec<Arc<RenderImage>>>,
}

impl FrameSlot {
    fn put(&self, frame: Frame) {
        // If the outgoing frame was a CPU one, it has to be dropped from gpui's
        // texture cache, so remember it.
        if let Some(Frame::Cpu(old)) = self.frame.replace(Some(frame)) {
            self.stale_cpu.borrow_mut().push(old);
        }
    }

    fn clear(&self) {
        if let Some(Frame::Cpu(old)) = self.frame.replace(None) {
            self.stale_cpu.borrow_mut().push(old);
        }
    }

    fn take_stale(&self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut *self.stale_cpu.borrow_mut())
    }

    fn has_stale(&self) -> bool {
        !self.stale_cpu.borrow().is_empty()
    }
}

struct ActivityClock(Cell<std::time::Instant>);

impl Default for ActivityClock {
    fn default() -> Self {
        Self(Cell::new(std::time::Instant::now()))
    }
}

// CEF may agree without a dialog, even though a different tab keeps the
// window open. A repeat close of that document can skip beforeunload.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CloseConsent {
    #[default]
    Unasked,
    Agreed,
    EditedAfterAgreement,
}

/// Shared state for one webview.
#[derive(Default)]
pub(crate) struct Shared {
    /// The rect gpui laid this out at, in window space. Used to translate mouse
    /// positions into view space.
    bounds: Cell<Bounds<Pixels>>,
    /// Windowed: a size CEF's view is kept at (at least) while set, whatever
    /// gpui lays it out at. See `Webview::hold_size`.
    held_size: Cell<Option<Size<Pixels>>>,
    /// Windowed: a rounded rect gpui draws over the page, its corner radius,
    /// and how much of the page shows through it. See `Webview::set_overlay`.
    overlay: Cell<Option<(Bounds<Pixels>, f32, f32)>>,
    /// Smaller holes for gpui to draw in, each a rounded rect: the bubbles
    /// of extensions. See `Webview::set_overlay_spots`.
    spots: RefCell<Vec<(Bounds<Pixels>, f32)>>,
    /// The logical size (DIP) gpui laid the view out at.
    view_size: Cell<Size<Pixels>>,
    /// The logical size reported by `RenderHandler::get_view_rect`. Trails
    /// `view_size`: it only changes when a resize is handed to CEF.
    reported_size: Cell<Size<Pixels>>,
    /// The scale factor reported by `RenderHandler::get_screen_info`.
    scale_factor: Cell<f32>,
    /// The latest frame of the page itself.
    view: FrameSlot,
    /// The latest frame of the popup layer, and where to draw it.
    popup: FrameSlot,
    popup_visible: Cell<bool>,
    popup_rect: Cell<Bounds<Pixels>>,
    /// Set when a new frame arrives; the pump picks this up and calls `notify()`.
    dirty: Cell<bool>,
    /// Set when `view_size` changed; the pump picks this up and calls
    /// `was_resized()`.
    resized: Cell<bool>,
    /// Page title and URL.
    title: RefCell<String>,
    url: RefCell<String>,
    /// Whether a page is loading, as reported by CEF's `LoadHandler`.
    is_loading: Cell<bool>,
    /// Whether what shows is broken: its load failed, or its process ended.
    /// Until it loads again, a page held in place may load it again.
    broken: Cell<bool>,
    /// Whether history navigation is possible.
    can_go_back: Cell<bool>,
    can_go_forward: Cell<bool>,
    /// The cursor the page wants, as reported by CEF's `OnCursorChange`.
    cursor: Cell<CursorStyle>,
    /// The text the OS IME is currently composing. The page owns the real text;
    /// this mirror exists only so the IME has something coherent to ask about.
    composition: RefCell<String>,
    /// Where CEF says the composition is on screen, in the webview's own
    /// coordinate space. Used to place the candidate window.
    composition_bounds: RefCell<Vec<Bounds<Pixels>>>,
    /// Whether the first frame has arrived, purely so the log can confirm the
    /// pipeline is alive.
    received_frame: Cell<bool>,
    /// Main-view frames delivered so far: a capture waits for this to move to
    /// know it holds a frame drawn after it asked.
    frames_painted: Cell<u64>,
    /// The browser, kept here so the message pump can reach `BrowserHost`
    /// without borrowing gpui's `App`.
    browser: RefCell<Option<Browser>>,
    /// Messages the page posted, waiting for the pump to emit them.
    messages: RefCell<Vec<String>>,
    /// Everything else the application should hear, in the same way.
    events: RefCell<Vec<crate::WebviewEvent>>,
    /// The webview is letting go of the browser, so `do_close` should finish
    /// it off rather than ask the application.
    closing: Cell<bool>,
    close_consent: Cell<CloseConsent>,
    /// What a popup of this browser's takes after it: the same right-click
    /// menu and keyboard shortcuts.
    popup_template: RefCell<Option<super::PopupTemplate>>,
    /// Where the main frame, and popups it opens, may go: see
    /// [`crate::Webview::set_navigation_filter`].
    navigation_filter: RefCell<Option<crate::NavigationFilter>>,
    /// Set on a popup: the page that opened it, its seed still waiting.
    popup_seed: RefCell<Option<super::PopupSeed>>,
    /// Popups of this page CEF is still creating, by its id for them.
    creating_popups: RefCell<std::collections::HashMap<i32, std::rc::Weak<Shared>>>,
    /// See `Webview::target_id`, and the session that finds it out.
    target_id: RefCell<Option<String>>,
    target_observer: RefCell<Option<cef::Registration>>,
    /// Per-tab in-process FFI DevTools transport and the registration keeping
    /// its persistent observer alive.
    devtools_ffi: RefCell<Option<(Arc<super::devtools_ffi::DevToolsFfi>, cef::Registration)>>,
    /// Agent input sent through [`Self::devtools_ffi`] and still waiting on
    /// the page; outlives any one attachment of it.
    input_in_flight: Arc<super::devtools_ffi::InputInFlight>,
    /// Per-tab browser-to-renderer IPC bridge.
    renderer_bridge: Arc<super::renderer_bridge::RendererBridge>,
    /// Off-screen mode: whether `BrowserHost::was_hidden(1)` is currently active.
    osr_hidden: Cell<bool>,
    /// Whether this webview is currently hidden (windowed or off-screen).
    hidden: Cell<bool>,
    /// Whether this Chromium tab is currently frozen via `Page.setWebLifecycleState`.
    frozen: Cell<bool>,
    /// The page's icon, decoded to BGRA, once CEF has downloaded it.
    favicon: RefCell<Option<Arc<RenderImage>>>,
    /// Bumped per favicon download, so a slow download for the previous page
    /// cannot replace the icon of the current one.
    favicon_request: Cell<u64>,
    /// Monotonically incremented whenever `favicon` is explicitly updated or
    /// cleared on cross-origin navigation, so callers can tell "no update yet"
    /// apart from "cleared to None".
    favicon_version: Cell<u64>,
    /// The page's background color as 0xRRGGBB, sampled from the edge of the
    /// latest frame. Fills the gap while a resize is catching up.
    backdrop: Cell<u32>,
    /// Windowed: when the page's veil lifts. A browser shows blank white
    /// before its first document is in, and for a moment after: a new tab
    /// flashed white in a dark window before a dark site painted. The page
    /// is kept out of sight until then, with what is behind it showing.
    veil: Cell<Option<std::time::Instant>>,
    /// When the pump last asked CEF for a frame, to pace begin-frames.
    last_begin_frame: Cell<Option<std::time::Instant>>,
    /// When this view last saw paint, load, resize, or input activity, so
    /// off-screen views can drop from 60Hz to an idle begin-frame rate once
    /// quiescent.
    last_activity: ActivityClock,
    /// The resize handed to CEF that it has not delivered a frame for yet:
    /// the frame size in device pixels, and when it was asked for. While set,
    /// no other resize is sent and the pump drives CEF's pipeline faster.
    resize_in_flight: Cell<Option<((usize, usize), std::time::Instant)>>,
    /// A wrong-size frame arrived during a resize; ask CEF to capture again.
    capture_refresh_wanted: Cell<bool>,
    /// When CEF was last asked to capture again, to pace those requests.
    last_capture_refresh: Cell<Option<std::time::Instant>>,
    /// Copies accelerated frames out of CEF's surface pool. Made on first use.
    #[cfg(target_os = "macos")]
    copier: RefCell<Option<super::copy::SurfaceCopier>>,
    /// Windowed mode: CEF's own view, and changes to it waiting for the pump
    /// (see `apply_native`).
    native_view: Cell<Option<super::native::NativeView>>,
    native_dirty: Cell<bool>,
    native_frame_dirty: Cell<bool>,
    native_hidden: Cell<Option<bool>>,
    native_keyboard: Cell<Option<bool>>,
    native_wake: Cell<bool>,
    pending_unfreeze: Cell<bool>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    was_occluded: Cell<bool>,
    native_queued_at: Cell<Option<std::time::Instant>>,
    /// Windowed mode: the gpui view of the window the page was last laid out
    /// in, while that is not the window its view is in yet.
    native_parent: Cell<Option<usize>>,
    /// The window the page was last laid out in, to hand it shortcuts and
    /// focus. `None` until the first layout.
    window: Cell<Option<gpui::AnyWindowHandle>>,
    /// Windowed mode: the application's shortcuts, taken from the page before
    /// it sees them, and the ones pressed since the pump last ran.
    reserved_shortcuts: RefCell<Vec<gpui::Keystroke>>,
    /// See [`crate::WebviewOptions::message_source`].
    message_source: RefCell<Option<String>>,
    pending_shortcuts: RefCell<Vec<gpui::Keystroke>>,
    /// The page's view when it is WebKit's and not Chromium's.
    #[cfg(target_os = "macos")]
    webkit: Cell<Option<super::webkit::WebKitPage>>,
    /// Windowed mode: a click moved the keyboard into the page.
    page_got_focus: Cell<bool>,
    /// Bounded ring buffer of normal web page console messages captured via
    /// `DisplayHandler::on_console_message`.
    console_logs: Arc<Mutex<VecDeque<crate::ConsoleLogEntry>>>,
    /// Full bounds of the display containing the host window (DIP).
    display_rect: Cell<ScreenRect>,
    /// Available (work area) bounds of the display containing the host window (DIP).
    display_avail_rect: Cell<ScreenRect>,
    /// Host window bounds in screen coordinates (DIP), or `None` before GPUI paints.
    window_screen_rect: Cell<Option<ScreenRect>>,
    /// Per-webview adblock toggle and blocked-request counter (shared with CEF's IO thread).
    adblock: Arc<super::adblock::AdblockControl>,
}

macro_rules! shared_accessors {
    (cell_get: $(($field:ident, $get:ident, $ty:ty)),* $(,)?) => {
        $(pub(crate) fn $get(&self) -> $ty { self.$field.get() })*
    };
    (cell_get_set: $(($field:ident, $get:ident, $set:ident, $ty:ty)),* $(,)?) => {
        $(
            pub(crate) fn $get(&self) -> $ty { self.$field.get() }
            pub(crate) fn $set(&self, val: $ty) { self.$field.set(val); }
        )*
    };
    (refcell_get_set: $(($field:ident, $get:ident, $set:ident, $ty:ty)),* $(,)?) => {
        $(
            pub(crate) fn $get(&self) -> $ty { self.$field.borrow().clone() }
            pub(crate) fn $set(&self, val: $ty) { *self.$field.borrow_mut() = val; }
        )*
    };
    (refcell_get: $(($field:ident, $get:ident, $ty:ty)),* $(,)?) => {
        $(pub(crate) fn $get(&self) -> $ty { self.$field.borrow().clone() })*
    };
    (refcell_take: $(($field:ident, $take:ident, $ty:ty)),* $(,)?) => {
        $(pub(crate) fn $take(&self) -> $ty { std::mem::take(&mut *self.$field.borrow_mut()) })*
    };
}

impl Shared {
    shared_accessors!(
        cell_get:
            (bounds, bounds, Bounds<Pixels>),
            (view_size, view_size, Size<Pixels>),
            (scale_factor, scale_factor, f32),
            (reported_size, reported_size, Size<Pixels>),
            (is_loading, is_loading, bool),
            (can_go_back, can_go_back, bool),
            (can_go_forward, can_go_forward, bool),
            (cursor, cursor, CursorStyle),
            (closing, is_closing, bool),
            (favicon_version, favicon_version, u64),
    );
    shared_accessors!(
        cell_get_set:
            (osr_hidden, osr_hidden, set_osr_hidden, bool),
            (hidden, is_hidden, set_hidden, bool),
            (frozen, is_frozen, set_frozen, bool),
            (backdrop, backdrop, set_backdrop, u32),
            (broken, is_broken, set_broken, bool),
    );
    shared_accessors!(
        refcell_get_set:
            (navigation_filter, navigation_filter, set_navigation_filter, Option<crate::NavigationFilter>),
            (reserved_shortcuts, reserved_shortcuts, set_reserved_shortcuts, Vec<gpui::Keystroke>),
            (message_source, message_source, set_message_source, Option<String>),
    );
    shared_accessors!(
        refcell_get:
            (popup_template, popup_template, Option<super::PopupTemplate>),
            (favicon, favicon, Option<Arc<RenderImage>>),
            (composition, composition, String),
            (title, title, String),
            (url, url, String),
    );
    shared_accessors!(
        refcell_take:
            (messages, take_messages, Vec<String>),
            (events, take_events, Vec<crate::WebviewEvent>),
            (pending_shortcuts, take_shortcuts, Vec<gpui::Keystroke>),
    );

    pub(crate) fn new(url: String) -> Rc<Self> {
        Rc::new(Self {
            // CEF rejects a zero-sized view, so start out non-zero.
            view_size: Cell::new(size(px(800.), px(600.))),
            reported_size: Cell::new(size(px(800.), px(600.))),
            scale_factor: Cell::new(1.),
            url: RefCell::new(url),
            backdrop: Cell::new(0xffffff),
            console_logs: Arc::new(Mutex::new(VecDeque::with_capacity(CONSOLE_LOG_CAPACITY))),
            display_rect: Cell::new(DEFAULT_DISPLAY_RECT),
            display_avail_rect: Cell::new(DEFAULT_DISPLAY_AVAIL_RECT),
            ..Default::default()
        })
    }

    pub(crate) fn adblock(&self) -> Arc<super::adblock::AdblockControl> {
        Arc::clone(&self.adblock)
    }

    /// Transitions a hidden, non-frozen Chromium page to frozen via `apply_frozen`.
    /// Returns `false` if WebKit, visible (`!is_hidden()`), already frozen, or
    /// `apply_frozen()` fails.
    pub(crate) fn transition_freeze(&self, apply_frozen: impl FnOnce() -> bool) -> bool {
        #[cfg(target_os = "macos")]
        if self.webkit().is_some() {
            return false;
        }
        if !self.is_hidden() || self.is_frozen() {
            return false;
        }
        if apply_frozen() {
            self.set_frozen(true);
            true
        } else {
            false
        }
    }

    /// Clears `frozen` and invokes `apply_active` if the page is currently frozen.
    pub(crate) fn transition_unfreeze(&self, apply_active: impl FnOnce()) {
        if !self.is_frozen() {
            return;
        }
        self.set_frozen(false);
        apply_active();
    }

    /// Updates `hidden` and unfreezes via `apply_active` when becoming visible.
    pub(crate) fn transition_hidden(&self, hidden: bool, apply_active: impl FnOnce()) {
        self.set_hidden(hidden);
        if !hidden {
            self.transition_unfreeze(apply_active);
        }
    }

    /// Updates `hidden` for a windowed view and queues the native hide/show.
    ///
    /// When showing a frozen windowed page (`hidden == false && is_frozen()`),
    /// `frozen` is cleared immediately and `pending_unfreeze` is set so
    /// `apply_native()` sends `Page.setWebLifecycleState("active")` only after
    /// `[NSView setHidden:NO]`. Hiding clears any stale `pending_unfreeze`.
    pub(crate) fn queue_windowed_hidden(&self, hidden: bool) {
        self.set_hidden(hidden);
        if hidden {
            self.pending_unfreeze.set(false);
        } else if self.is_frozen() {
            self.set_frozen(false);
            self.pending_unfreeze.set(true);
        }
        self.request_native_hidden(hidden);
    }

    pub(crate) fn take_pending_unfreeze(&self) -> bool {
        self.pending_unfreeze.replace(false)
    }

    #[cfg(test)]
    pub(crate) fn pending_unfreeze(&self) -> bool {
        self.pending_unfreeze.get()
    }

    #[cfg(test)]
    pub(crate) fn native_wake_pending(&self) -> bool {
        self.native_wake.get()
    }

    #[cfg(test)]
    pub(crate) fn native_hidden_pending(&self) -> Option<bool> {
        self.native_hidden.get()
    }

    /// Records the current `NSWindow` occlusion visibility and returns `true`
    /// when transitioning from occluded to visible.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn record_occlusion_transition(&self, visible: bool) -> bool {
        let was_occluded = self.was_occluded.replace(!visible);
        was_occluded && visible
    }

    /// Detects occlusion-to-visible transitions on the hosting `NSWindow` and
    /// queues a native wake immediately when returning from Stage Manager.
    #[cfg(target_os = "macos")]
    pub(crate) fn check_occlusion_recovery(&self) {
        let Some(view) = self.native_view.get() else {
            return;
        };
        let visible = view.window_is_visible();
        if self.record_occlusion_transition(visible) && !self.is_hidden() {
            self.request_native_wake();
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn check_occlusion_recovery(&self) {}

    pub(crate) fn set_adblock_enabled(&self, enabled: bool) {
        self.adblock.set_enabled(enabled);
    }

    pub(crate) fn adblock_enabled(&self) -> bool {
        self.adblock.is_enabled()
    }

    pub(crate) fn adblock_blocked_count(&self) -> u64 {
        self.adblock.blocked_count()
    }

    /// Queue a message the page posted; the pump emits it on its next pass.
    /// Keeps the DevTools session open until the page's target id arrives.
    pub(crate) fn set_target_observer(&self, observer: Option<cef::Registration>) {
        *self.target_observer.borrow_mut() = observer;
    }

    pub(crate) fn set_target_id(&self, target: String) {
        *self.target_id.borrow_mut() = Some(target);
        self.mark_dirty();
    }

    pub(crate) fn target_id(&self) -> Option<String> {
        self.target_id.borrow().clone()
    }

    /// Ends the DevTools session once it has answered. From the pump, since
    /// dropping it inside CEF's callback would not be safe.
    pub(crate) fn end_target_session(&self) {
        if self.target_id.borrow().is_some() {
            self.target_observer.borrow_mut().take();
        }
    }

    /// Lazily attaches and returns the per-tab in-process CEF FFI DevTools
    /// transport. Returns `None` if no browser/host exists or attaching fails.
    pub(crate) fn devtools_ffi(&self) -> Option<Arc<super::devtools_ffi::DevToolsFfi>> {
        if let Some((ffi, _)) = self.devtools_ffi.borrow().as_ref() {
            if ffi.is_alive() {
                return Some(ffi.clone());
            }
        }
        let browser = self.browser.borrow().clone()?;
        let host = browser.host()?;
        let (ffi, registration) =
            super::devtools_ffi::DevToolsFfi::attach(browser, &host, self.input_in_flight.clone())?;
        *self.devtools_ffi.borrow_mut() = Some((ffi.clone(), registration));
        Some(ffi)
    }

    /// Tears down the per-tab FFI DevTools transport (on browser close).
    pub(crate) fn close_devtools_ffi(&self) {
        if let Some((ffi, _registration)) = self.devtools_ffi.borrow_mut().take() {
            ffi.mark_dead();
        }
    }

    /// Whether agent input is waiting on the page for a frame (see
    /// [`super::devtools_ffi::InputInFlight`]).
    pub(crate) fn agent_input_waiting(&self) -> bool {
        self.input_in_flight.urgent()
    }

    /// Returns this tab's direct browser-to-renderer IPC bridge.
    pub(crate) fn renderer_bridge(&self) -> Arc<super::renderer_bridge::RendererBridge> {
        self.renderer_bridge.clone()
    }

    /// Appends a console message to the bounded ring buffer (capacity 200).
    pub(crate) fn push_console_log(&self, level: &str, text: String, source: String, line: i32) {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let mut logs = self.console_logs.lock().unwrap_or_else(|e| e.into_inner());
        if logs.len() >= CONSOLE_LOG_CAPACITY {
            logs.pop_front();
        }
        logs.push_back(crate::ConsoleLogEntry {
            level: level.to_string(),
            text,
            source,
            line,
            timestamp,
        });
    }

    /// Returns up to the last `limit` captured console entries in chronological
    /// order. When `clear` is true, empties the buffer after copying.
    pub(crate) fn console_logs(&self, clear: bool, limit: usize) -> Vec<crate::ConsoleLogEntry> {
        let mut logs = self.console_logs.lock().unwrap_or_else(|e| e.into_inner());
        let start = logs.len().saturating_sub(limit);
        let entries: Vec<_> = logs.iter().skip(start).cloned().collect();
        if clear {
            logs.clear();
        }
        entries
    }

    /// Updates cached display and host-window screen geometry. Returns `true`
    /// if any stored rectangle changed.
    pub(crate) fn set_screen_metrics(
        &self,
        display: Option<(Rect, Rect)>,
        window_rect: Option<Rect>,
    ) -> bool {
        let mut changed = false;
        if let Some((full, avail)) = display {
            let full = ScreenRect::from(full);
            if full.width > 0 && full.height > 0 {
                let avail = ScreenRect::from(avail);
                let mut avail = if avail.width > 0 && avail.height > 0 {
                    avail
                } else {
                    full
                };
                if avail == full && full.height > MENU_BAR_INSET {
                    avail.y += MENU_BAR_INSET;
                    avail.height -= MENU_BAR_INSET;
                }
                if self.display_rect.get() != full {
                    self.display_rect.set(full);
                    changed = true;
                }
                if self.display_avail_rect.get() != avail {
                    self.display_avail_rect.set(avail);
                    changed = true;
                }
            }
        }
        if let Some(rect) = window_rect {
            let rect = ScreenRect::from(rect);
            if rect.width > 0 && rect.height > 0 && self.window_screen_rect.get() != Some(rect) {
                self.window_screen_rect.set(Some(rect));
                changed = true;
            }
        }
        changed
    }

    /// Returns `(display_rect, display_avail_rect)` in DIP screen coordinates.
    pub(crate) fn screen_rects(&self) -> (Rect, Rect) {
        (
            self.display_rect.get().into(),
            self.display_avail_rect.get().into(),
        )
    }

    /// Returns the host window's screen rectangle for `RenderHandler::root_screen_rect`.
    pub(crate) fn window_screen_rect(&self) -> Rect {
        let view = self.view_size.get();
        let view_w = (f32::from(view.width).round() as i32).max(1);
        let view_h = (f32::from(view.height).round() as i32).max(1);
        if let Some(mut rect) = self.window_screen_rect.get() {
            if rect.width > 0 && rect.height > 0 {
                if rect.height < view_h + 28 {
                    rect.height = view_h + 28;
                }
                return rect.into();
            }
        }
        Rect {
            x: 80,
            y: 60,
            width: view_w,
            height: view_h + 44,
        }
    }

    /// Translates view-local DIP coordinates to screen coordinates.
    pub(crate) fn screen_point(&self, view_x: i32, view_y: i32) -> (i32, i32) {
        let win = self.window_screen_rect();
        let view_origin = self.bounds.get().origin;
        let screen_x = win.x + f32::from(view_origin.x).round() as i32 + view_x;
        let screen_y = win.y + f32::from(view_origin.y).round() as i32 + view_y;
        (screen_x, screen_y)
    }

    /// Drops retained off-screen frame and GPU copy buffers when hiding an OSR
    /// view. Any displaced CPU frame is queued in `stale_cpu` and `dirty` is
    /// set so the pump drops it from gpui's texture cache.
    pub(crate) fn release_osr_buffers(&self) {
        self.view.clear();
        self.popup.clear();
        #[cfg(target_os = "macos")]
        {
            *self.copier.borrow_mut() = None;
        }
        if self.view.has_stale() || self.popup.has_stale() {
            self.dirty.set(true);
        }
    }

    pub(crate) fn push_message(&self, message: String) {
        self.messages.borrow_mut().push(message);
        self.dirty.set(true);
        self.note_activity();
    }

    /// Queues an event; the pump emits it on its next pass, with gpui's App
    /// free to be borrowed.
    pub(crate) fn push_event(&self, event: crate::WebviewEvent) {
        self.events.borrow_mut().push(event);
        self.dirty.set(true);
        self.note_activity();
        super::pump::schedule(0.);
    }

    pub(crate) fn note_close_agreement(&self) {
        self.close_consent.set(CloseConsent::Agreed);
    }

    pub(crate) fn note_document_edit(&self) {
        if self.close_consent.get() == CloseConsent::Agreed {
            self.close_consent.set(CloseConsent::EditedAfterAgreement);
        }
    }

    pub(crate) fn needs_close_confirmation(&self) -> bool {
        self.close_consent.get() == CloseConsent::EditedAfterAgreement
    }

    pub(crate) fn reset_close_consent(&self) {
        self.close_consent.set(CloseConsent::Unasked);
    }

    pub(crate) fn set_closing(&self) {
        self.closing.set(true);
    }

    /// Closes the browser for good, once, for quitting.
    pub(crate) fn close_for_quit(&self) {
        if !self.closing.replace(true) {
            if let Some(host) = self.host() {
                use cef::ImplBrowserHost as _;
                host.close_browser(1);
            }
        }
    }

    /// The browser's id, or zero before it exists.
    pub(crate) fn browser_id(&self) -> i32 {
        self.browser
            .borrow()
            .as_ref()
            .map_or(0, |browser| browser.identifier())
    }

    pub(crate) fn set_popup_template(&self, template: super::PopupTemplate) {
        *self.popup_template.borrow_mut() = Some(template);
    }

    /// Whether the navigation filter, if any, lets the page go to `url`.
    pub(crate) fn may_navigate(&self, url: &str) -> bool {
        // Cloned out first: the filter is the application's code, and must
        // not run with this borrowed.
        let filter = self.navigation_filter();
        filter.is_none_or(|filter| filter(url))
    }

    pub(crate) fn set_popup_seed(&self, seed: super::PopupSeed) {
        *self.popup_seed.borrow_mut() = Some(seed);
    }

    pub(crate) fn popup_creating(&self, id: i32, popup: &Rc<Shared>) {
        self.creating_popups
            .borrow_mut()
            .insert(id, Rc::downgrade(popup));
    }

    pub(crate) fn popup_created(&self, id: i32) {
        self.creating_popups.borrow_mut().remove(&id);
    }

    pub(crate) fn abort_popup(&self, id: i32) {
        let popup = self.creating_popups.borrow_mut().remove(&id);
        if let Some(popup) = popup.and_then(|popup| popup.upgrade()) {
            drop(popup.take_popup_seed());
        }
    }

    pub(crate) fn take_popup_seed(&self) -> Option<super::PopupSeed> {
        self.popup_seed.borrow_mut().take()
    }

    /// gpui's view the page is in, to put a popup in too.
    pub(crate) fn native_parent_view(&self) -> Option<*mut std::ffi::c_void> {
        self.native_view.get().map(|view| view.host_ptr())
    }

    /// Called from gpui's prepaint. Raises `resized` when the size changed.
    /// `parent` is the gpui view of the window laying the page out: a
    /// windowed page moves there if it is somewhere else.
    pub(crate) fn set_layout(
        &self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        parent: Option<*mut std::ffi::c_void>,
    ) {
        if let Some(view) = self.native_view.get() {
            if let Some(parent) = parent.filter(|parent| *parent != view.host_ptr()) {
                // In another window now. The move waits for the pump, like
                // every other view change; the frame follows it there.
                self.bounds.set(bounds);
                self.view_size.set(bounds.size);
                self.scale_factor.set(scale_factor);
                self.request_native_parent(parent);
                return;
            }
            // Windowed: CEF follows its view's frame by itself, so moving the
            // view is all there is to do. It moves now, in the frame gpui is
            // laying out, not on the pump's next tick: a page a tick behind
            // trails and jitters while the sidebar slides or the window
            // resizes. Chromium handles the frame change asynchronously, so
            // nothing calls back into gpui from here.
            self.bounds.set(bounds);
            self.apply_native_frame(view);
            self.view_size.set(bounds.size);
            self.scale_factor.set(scale_factor);
            return;
        }
        self.bounds.set(bounds);

        let new_size = size(
            px(f32::from(bounds.size.width).max(1.)),
            px(f32::from(bounds.size.height).max(1.)),
        );
        let old_size = self.view_size.get();
        // Ignore sub-pixel differences, so was_resized() is not called every frame.
        if (f32::from(old_size.width) - f32::from(new_size.width)).abs() >= 1.
            || (f32::from(old_size.height) - f32::from(new_size.height)).abs() >= 1.
            || (self.scale_factor.get() - scale_factor).abs() >= f32::EPSILON
        {
            self.view_size.set(new_size);
            self.scale_factor.set(scale_factor);
            log::debug!(target: "perf", "layout resized to {new_size:?} @{scale_factor}");
            self.resized.set(true);
            // Have the pump tell CEF right away rather than on its next tick:
            // during a live resize every frame of delay shows as the page
            // lagging the window. Not called directly from here, mid-layout:
            // CEF can spin the run loop inside was_resized(), and anything gpui
            // handles from there (macOS validating the menu bar, for one) finds
            // the App already borrowed and panics.
            super::pump::schedule(0.);
        }
    }

    pub(crate) fn set_browser(&self, browser: Browser) {
        *self.browser.borrow_mut() = Some(browser);
    }

    pub(crate) fn host(&self) -> Option<BrowserHost> {
        self.browser
            .borrow()
            .as_ref()
            .and_then(|browser| browser.host())
    }

    /// Windowed: keeps CEF's view at least `size`, or lets it follow gpui's
    /// layout again with `None`.
    pub(crate) fn hold_size(&self, size: Option<Size<Pixels>>) {
        if self.held_size.replace(size) != size {
            if let Some(view) = self.native_view.get() {
                self.apply_native_frame(view);
            }
        }
    }

    /// Windowed: cuts `overlay` out of the page for gpui to draw in.
    pub(crate) fn set_overlay(&self, overlay: Option<(Bounds<Pixels>, f32, f32)>) {
        if self.overlay.replace(overlay) != overlay {
            log::debug!(target: "input", "overlay {:?}, native view {}", overlay.map(|o| o.0), self.native_view.get().is_some());
            if let Some(view) = self.native_view.get() {
                self.apply_native_frame(view);
            }
        }
    }

    /// Windowed: cuts each of `spots` out of the page too.
    pub(crate) fn set_overlay_spots(&self, spots: Vec<(Bounds<Pixels>, f32)>) {
        if *self.spots.borrow() == spots {
            return;
        }
        *self.spots.borrow_mut() = spots;
        if let Some(view) = self.native_view.get() {
            self.apply_native_frame(view);
        }
    }

    pub(crate) fn set_rounded_corners(&self, radius: f32, bottom_only: bool) {
        if let Some(view) = self.native_view.get() {
            view.set_rounded_corners(radius, bottom_only);
        }
    }

    /// Moves the native view to the laid-out bounds. It skips frames it is
    /// already at.
    fn apply_native_frame(&self, view: super::native::NativeView) {
        // The sidebar's hole, with the page faint in it, or else the spots,
        // with none of the page in them.
        if let Some(overlay) = self.overlay.get() {
            view.set_frame(self.bounds.get(), self.held_size.get(), &[overlay]);
            return;
        }
        let spots = self.spots.borrow();
        if spots.is_empty() {
            view.set_frame(self.bounds.get(), self.held_size.get(), &[]);
            return;
        }
        let holes: Vec<_> = spots
            .iter()
            .map(|(bounds, radius)| (*bounds, *radius, 0.))
            .collect();
        view.set_frame(self.bounds.get(), self.held_size.get(), &holes);
    }

    pub(crate) fn put_frame(&self, frame: Frame) {
        // One line in the log is enough to tell which path is live.
        if !self.received_frame.replace(true) {
            match &frame {
                #[cfg(target_os = "macos")]
                Frame::Accelerated(buffer) => log::info!(
                    "first frame via shared IOSurface: {}x{}",
                    buffer.get_width(),
                    buffer.get_height()
                ),
                Frame::Cpu(image) => {
                    let size = image.size(0);
                    log::info!(
                        "first frame via CPU copy: {}x{} (accelerated path unavailable)",
                        size.width.0,
                        size.height.0
                    )
                }
            }
        }

        self.view.put(frame);
        self.frames_painted.set(self.frames_painted.get() + 1);
        self.dirty.set(true);
        self.note_activity();
    }

    pub(crate) fn frames_painted(&self) -> u64 {
        self.frames_painted.get()
    }

    /// The popup layer CEF paints for `<select>` dropdowns and the like.
    pub(crate) fn put_popup_frame(&self, frame: Frame) {
        log::debug!("popup frame");
        self.popup.put(frame);
        self.dirty.set(true);
        self.note_activity();
    }

    pub(crate) fn set_popup_visible(&self, visible: bool) {
        log::debug!("popup {}", if visible { "shown" } else { "hidden" });
        self.popup_visible.set(visible);
        if !visible {
            // Keeping the last frame around would leave a ghost dropdown behind.
            self.popup.clear();
        }
        self.dirty.set(true);
        self.note_activity();
    }

    /// Where the popup goes, in the webview's own coordinate space.
    pub(crate) fn set_popup_rect(&self, rect: Bounds<Pixels>) {
        log::debug!("popup rect {rect:?}");
        self.popup_rect.set(rect);
        self.dirty.set(true);
        self.note_activity();
    }

    pub(crate) fn with_frame<R>(&self, f: impl FnOnce(Option<&Frame>) -> R) -> R {
        f(self.view.frame.borrow().as_ref())
    }

    pub(crate) fn current_cpu_frame(&self) -> Option<Arc<RenderImage>> {
        match self.view.frame.borrow().as_ref() {
            Some(Frame::Cpu(image)) => Some(Arc::clone(image)),
            _ => None,
        }
    }

    /// Runs `f` with the popup frame and its rect, but only while it is showing.
    pub(crate) fn with_popup<R>(&self, f: impl FnOnce(Option<(&Frame, Bounds<Pixels>)>) -> R) -> R {
        if !self.popup_visible.get() {
            return f(None);
        }
        let rect = self.popup_rect.get();
        f(self
            .popup
            .frame
            .borrow()
            .as_ref()
            .map(|frame| (frame, rect)))
    }

    /// Takes the stale frames that gpui should release from its texture cache.
    pub(crate) fn take_stale_cpu_frames(&self) -> Vec<Arc<RenderImage>> {
        let mut stale = self.view.take_stale();
        stale.extend(self.popup.take_stale());
        stale
    }

    pub(crate) fn take_dirty(&self) -> bool {
        self.dirty.replace(false)
    }

    /// Windowed mode: CEF's own view of the page.
    #[cfg(target_os = "macos")]
    pub(crate) fn native_page_ptr(&self) -> Option<*mut std::ffi::c_void> {
        self.native_view.get().map(|view| view.page_ptr())
    }

    /// Whether the page has history to go to, forward or back.
    #[cfg(target_os = "macos")]
    pub(crate) fn can_navigate(&self, forward: bool) -> bool {
        self.browser.borrow().as_ref().is_some_and(|browser| {
            let can = if forward {
                browser.can_go_forward()
            } else {
                browser.can_go_back()
            };
            can != 0
        })
    }

    /// Goes forward or back in the page's history, if it can. Says whether
    /// it went.
    #[cfg(target_os = "macos")]
    pub(crate) fn navigate_history(&self, forward: bool) -> bool {
        if !self.can_navigate(forward) {
            return false;
        }
        if let Some(browser) = self.browser.borrow().as_ref() {
            if forward {
                browser.go_forward();
            } else {
                browser.go_back();
            }
        }
        self.note_activity();
        true
    }

    /// Windowed mode: gives up CEF's view, for good.
    pub(crate) fn take_native_view(&self) -> Option<super::native::NativeView> {
        self.native_view.take()
    }

    /// Windowed mode: adopts CEF's view.
    pub(crate) fn set_native_view(&self, view: super::native::NativeView) {
        self.native_view.set(Some(view));
        self.native_frame_dirty.set(true);
        self.native_dirty.set(true);
        super::pump::schedule(0.);
    }

    pub(crate) fn is_windowed(&self) -> bool {
        self.native_view.get().is_some()
    }

    pub(crate) fn has_pending_native(&self) -> bool {
        self.native_dirty.get() || self.veil.get().is_some()
    }

    /// Hides the windowed page's view straight away, for a closing tab: there
    /// is no later pump tick for it once the webview is gone.
    pub(crate) fn hide_native_view_now(&self) {
        // Left in place: closing the browser still needs it (`do_close`).
        if let Some(view) = self.native_view.get() {
            view.set_hidden(true);
        }
    }

    pub(crate) fn request_native_hidden(&self, hidden: bool) {
        if self.native_queued_at.get().is_none() {
            self.native_queued_at.set(Some(std::time::Instant::now()));
        }
        self.native_hidden.set(Some(hidden));
        self.native_dirty.set(true);
        super::pump::schedule(0.);
    }

    pub(crate) fn request_native_wake(&self) {
        if self.native_queued_at.get().is_none() {
            self.native_queued_at.set(Some(std::time::Instant::now()));
        }
        self.native_wake.set(true);
        self.native_dirty.set(true);
        super::pump::schedule(0.);
    }

    /// Windowed: moves the page into the window whose gpui view is `parent`
    /// on the pump's next pass.
    pub(crate) fn request_native_parent(&self, parent: *mut std::ffi::c_void) {
        let current = self.native_view.get().map(|view| view.host_ptr());
        let wanted = (current != Some(parent)).then_some(parent as usize);
        self.native_parent.set(wanted);
        if wanted.is_some() {
            self.native_frame_dirty.set(true);
            self.native_dirty.set(true);
            super::pump::schedule(0.);
        }
    }

    /// Whether a move to another window is still waiting for the pump.
    pub(crate) fn native_parent_pending(&self) -> bool {
        self.native_parent.get().is_some()
    }

    pub(crate) fn set_window(&self, window: gpui::AnyWindowHandle) {
        self.window.set(Some(window));
    }

    pub(crate) fn window(&self) -> Option<gpui::AnyWindowHandle> {
        self.window.get()
    }

    /// Windowed: whether the page's own view has the keyboard, so that
    /// Chromium takes keys straight from AppKit.
    /// Whether `view` is this windowed page's view or one inside it.
    #[cfg(target_os = "macos")]
    pub(crate) fn page_holds(&self, view: &objc2::runtime::AnyObject) -> bool {
        self.native_view
            .get()
            .is_some_and(|native| native.holds(view))
    }

    pub(crate) fn page_has_keyboard(&self) -> bool {
        self.native_view
            .get()
            .is_some_and(|view| view.has_keyboard())
    }

    pub(crate) fn request_native_keyboard(&self, page: bool) {
        if self.native_queued_at.get().is_none() {
            self.native_queued_at.set(Some(std::time::Instant::now()));
        }
        self.native_keyboard.set(Some(page));
        self.native_dirty.set(true);
        super::pump::schedule(0.);
    }

    /// Applies view changes queued from gpui callbacks. Runs from the pump,
    /// with gpui's App unborrowed, because AppKit and Chromium can call back
    /// into the app from inside these.
    pub(crate) fn apply_native(&self) {
        if !self.has_pending_native() {
            return;
        }
        let Some(mut view) = self.native_view.get() else {
            return;
        };
        self.native_dirty.set(false);
        let queue_wait_ms = self
            .native_queued_at
            .take()
            .map(|at| at.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let exec_start = std::time::Instant::now();
        if let Some(parent) = self.native_parent.take() {
            view.move_to(parent as *mut std::ffi::c_void);
            self.native_view.set(Some(view));
        }
        if self.native_frame_dirty.replace(false) {
            self.apply_native_frame(view);
        }
        let hidden_val = self.native_hidden.take();
        if let Some(hidden) = hidden_val {
            view.set_hidden(hidden);
            if hidden {
                self.pending_unfreeze.set(false);
            } else if !self.is_hidden() && self.take_pending_unfreeze() {
                if let Some(host) = self.host() {
                    send_web_lifecycle_state(&host, "active");
                }
            }
        }
        if self
            .veil
            .get()
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            self.veil.set(None);
            view.set_veiled(false);
        }
        let wake_val = self.native_wake.take();
        if wake_val && !self.is_hidden() {
            self.pending_unfreeze.set(false);
            view.wake_after_occlusion();
            if let Some(host) = self.host() {
                use cef::ImplBrowserHost as _;
                host.notify_screen_info_changed();
                host.invalidate(cef::PaintElementType::VIEW);
                send_web_lifecycle_state(&host, "active");
            }
        }
        let keyboard_val = self.native_keyboard.take();
        if let Some(page) = keyboard_val {
            view.take_keyboard(page);
        }
        let exec_ms = exec_start.elapsed().as_secs_f64() * 1000.0;
        if hidden_val.is_some() || queue_wait_ms >= 16.0 || exec_ms >= 8.0 {
            crate::perf::record_event(
                "native_apply",
                serde_json::json!({
                    "queue_wait_ms": queue_wait_ms,
                    "exec_ms": exec_ms,
                    "hidden_changed": hidden_val.is_some(),
                    "hidden": hidden_val,
                    "keyboard_changed": keyboard_val.is_some(),
                }),
            );
            if queue_wait_ms >= 16.0 || exec_ms >= 8.0 {
                crate::perf::signpost_event(
                    "native_apply",
                    &format!("wait={queue_wait_ms:.1}ms exec={exec_ms:.1}ms hidden={hidden_val:?}"),
                );
                log::debug!(
                    target: "perf",
                    "native_apply wait={queue_wait_ms:.1}ms exec={exec_ms:.1}ms hidden_changed={} hidden={hidden_val:?} keyboard_changed={}",
                    hidden_val.is_some(),
                    keyboard_val.is_some(),
                );
            }
        }
    }

    /// Only the WebKit page (macOS) asks this; CEF pages route keys through
    /// `shortcut_candidates`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn is_reserved_shortcut(&self, keystroke: &gpui::Keystroke) -> bool {
        let matches = |reserved: &gpui::Keystroke| {
            reserved.modifiers == keystroke.modifiers && reserved.key == keystroke.key
        };
        self.reserved_shortcuts.borrow().iter().any(matches)
            || EVERY_PAGE_SHORTCUTS.with(|shortcuts| shortcuts.borrow().iter().any(matches))
            || UNTIL_TYPING_SHORTCUTS.with(|shortcuts| shortcuts.borrow().iter().any(matches))
    }

    /// Who gets a key, read as any of `candidates` (see
    /// `input::shortcut_candidates`), and as which keystroke the browser
    /// would run it: the reading with the greatest route wins.
    pub(crate) fn shortcut_route(
        &self,
        candidates: &[gpui::Keystroke],
    ) -> (super::input::ShortcutRoute, Option<gpui::Keystroke>) {
        let mut best = (super::input::ShortcutRoute::Page, None);
        for keystroke in candidates {
            let matches = |reserved: &gpui::Keystroke| {
                reserved.modifiers == keystroke.modifiers && reserved.key == keystroke.key
            };
            let bound = self.reserved_shortcuts.borrow().iter().any(matches)
                || EVERY_PAGE_SHORTCUTS.with(|shortcuts| shortcuts.borrow().iter().any(matches));
            let held =
                UNTIL_TYPING_SHORTCUTS.with(|shortcuts| shortcuts.borrow().iter().any(matches));
            let route = super::input::route_shortcut(keystroke, bound, held);
            if route > best.0 {
                best = (route, Some(keystroke.clone()));
            }
        }
        best
    }

    pub(crate) fn push_shortcut(&self, keystroke: gpui::Keystroke) {
        self.pending_shortcuts.borrow_mut().push(keystroke);
        // Handed to gpui by the pump, which may be ticking slowly while idle.
        super::pump::schedule(0.);
    }

    pub(crate) fn set_page_got_focus(&self) {
        self.page_got_focus.set(true);
        super::pump::schedule(0.);
    }

    pub(crate) fn take_page_got_focus(&self) -> bool {
        self.page_got_focus.replace(false)
    }

    /// Copies a CEF frame into a buffer that stays valid after the paint
    /// callback returns. See [`super::copy`].
    #[cfg(target_os = "macos")]
    pub(crate) fn copy_accelerated_frame(
        &self,
        source: &core_video::pixel_buffer::CVPixelBuffer,
        is_popup: bool,
    ) -> Result<core_video::pixel_buffer::CVPixelBuffer, String> {
        let mut copier = self.copier.borrow_mut();
        let copier = match copier.as_mut() {
            Some(copier) => copier,
            None => copier.insert(super::copy::SurfaceCopier::new()?),
        };
        copier.copy(source, is_popup)
    }

    /// Whether to hand CEF a resize now. If so, the reported size moves to the
    /// laid-out size and the resize counts as in flight until a frame at that
    /// size arrives.
    ///
    /// One resize at a time, mirroring CEF's own resize hold: after a resize
    /// it queues further ones until a frame at the new size arrives. Sending
    /// only the latest size once that frame is in skips the in-between sizes a
    /// drag passes through, and knowing which size is in flight is what lets
    /// [`Self::frame_arrived`] spot a capture at the wrong size.
    pub(crate) fn take_resize_to_send(&self) -> bool {
        if !self.resized.get() {
            return false;
        }
        if let Some((_, since)) = self.resize_in_flight.get() {
            // A frame that never comes (a page that paints nothing new, say)
            // must not hold resizing up forever.
            if since.elapsed() < std::time::Duration::from_millis(500) {
                return false;
            }
        }
        self.resized.set(false);
        let reported = self.view_size.get();
        self.reported_size.set(reported);
        let scale = self.scale_factor.get();
        // CEF expects ScaleToCeiledSize of the whole-DIP view rect.
        let device = |dips: Pixels| (f32::from(dips).round() * scale).ceil() as usize;
        self.resize_in_flight.set(Some((
            (device(reported.width), device(reported.height)),
            std::time::Instant::now(),
        )));
        self.note_activity();
        true
    }

    /// Whether CEF still owes a frame for the resize in flight.
    pub(crate) fn resize_in_flight(&self) -> bool {
        self.resize_in_flight.get().is_some()
    }

    /// A page frame arrived at `width`x`height` device pixels. If it is the
    /// size the resize in flight asked for, that resize is done, and the next
    /// one (if the window kept moving) can go out straight away.
    pub(crate) fn frame_arrived(&self, width: usize, height: usize) {
        let Some(((want_width, want_height), _)) = self.resize_in_flight.get() else {
            return;
        };
        if want_width.abs_diff(width) <= 1 && want_height.abs_diff(height) <= 1 {
            self.resize_in_flight.set(None);
            if self.resized.get() {
                super::pump::schedule(0.);
            }
        } else {
            self.capture_refresh_wanted.set(true);
            super::pump::schedule(0.);
        }
    }

    /// Whether to ask CEF to capture the page again (`BrowserHost::invalidate`).
    ///
    /// This works around a CEF quirk: its capturer only switches to a new
    /// resolution after the renderer's first frame at the new size, so that
    /// frame is captured at the old size. CEF's resize hold waits for a frame
    /// at the new size, and on a page with nothing else changing no further
    /// capture happens: the hold, and with it every later resize, is stuck
    /// for good. Asking for a fresh capture produces the frame it waits for.
    /// Asked for when a wrong-size frame arrives mid-resize, and every 50ms
    /// while a resize is in flight in case no frame arrives at all.
    pub(crate) fn take_capture_refresh(&self) -> bool {
        let now = std::time::Instant::now();
        let stale = self.resize_in_flight.get().is_some()
            && self
                .last_capture_refresh
                .get()
                .is_none_or(|last| now.duration_since(last).as_millis() >= 50);
        if self.capture_refresh_wanted.replace(false) || stale {
            self.last_capture_refresh.set(Some(now));
            return true;
        }
        false
    }

    /// Whether a begin-frame is due, `interval` seconds after the last one.
    /// Records the frame when it is.
    pub(crate) fn begin_frame_due(&self, interval: f64) -> bool {
        let now = std::time::Instant::now();
        // A little slack, so timer jitter does not skip a whole frame.
        let due = self
            .last_begin_frame
            .get()
            .is_none_or(|last| now.duration_since(last).as_secs_f64() >= interval * 0.9);
        if due {
            self.last_begin_frame.set(Some(now));
        }
        due
    }

    /// How long after the last paint, load, or input activity an off-screen
    /// view stays at 60Hz before dropping to the idle begin-frame rate.
    const OSR_ACTIVE_WINDOW: std::time::Duration = std::time::Duration::from_millis(1500);

    /// Records paint, load, resize, or input activity so an off-screen view
    /// keeps 60Hz begin-frames for [`Self::OSR_ACTIVE_WINDOW`].
    pub(crate) fn note_activity(&self) {
        self.last_activity.0.set(std::time::Instant::now());
    }

    /// Whether an off-screen view needs 60Hz begin-frames right now: while a
    /// resize is in flight, while loading, or within [`Self::OSR_ACTIVE_WINDOW`]
    /// of recent paint/input activity.
    pub(crate) fn osr_active(&self) -> bool {
        self.resize_in_flight()
            || self.is_loading()
            || self.last_activity.0.get().elapsed() < Self::OSR_ACTIVE_WINDOW
    }

    /// Veils the page until `after` from now at the latest.
    pub(crate) fn veil(&self, after: std::time::Duration) {
        if let Some(view) = self.native_view.get() {
            view.set_veiled(true);
            self.veil.set(Some(std::time::Instant::now() + after));
            self.native_dirty.set(true);
            // The pump lifts it, so have it wake on time.
            super::pump::schedule(after.as_secs_f64());
        }
    }

    /// Brings the veil's lifting forward to `after` from now, if the page
    /// is veiled and that is sooner.
    pub(crate) fn lift_veil(&self, after: std::time::Duration) {
        let at = std::time::Instant::now() + after;
        if self.veil.get().is_some_and(|set| at < set) {
            self.veil.set(Some(at));
            self.native_dirty.set(true);
            super::pump::schedule(after.as_secs_f64());
        }
    }

    #[cfg(test)]
    pub(crate) fn take_resized(&self) -> bool {
        self.resized.replace(false)
    }

    pub(crate) fn set_title(&self, title: String) {
        *self.title.borrow_mut() = title;
        self.dirty.set(true);
        self.note_activity();
    }

    /// Starts a favicon download and returns its ticket for
    /// [`Self::set_favicon`].
    pub(crate) fn next_favicon_request(&self) -> u64 {
        let ticket = self.favicon_request.get() + 1;
        self.favicon_request.set(ticket);
        ticket
    }

    /// Stores a downloaded icon, unless a newer download has started since.
    pub(crate) fn set_favicon(&self, ticket: u64, icon: Option<Arc<RenderImage>>) {
        if ticket != self.favicon_request.get() {
            return;
        }
        *self.favicon.borrow_mut() = icon;
        self.favicon_version.set(self.favicon_version.get() + 1);
        self.dirty.set(true);
        self.note_activity();
    }

    pub(crate) fn set_url(&self, url: String) {
        let prev = self.url.borrow().clone();
        if !prev.is_empty() {
            let prev_origin = favicon_origin_key(&prev);
            let next_origin = favicon_origin_key(&url);
            if prev_origin != next_origin || (next_origin.is_none() && prev != url) {
                self.next_favicon_request();
                *self.favicon.borrow_mut() = None;
                self.favicon_version.set(self.favicon_version.get() + 1);
            }
        }
        *self.url.borrow_mut() = url;
        self.dirty.set(true);
        self.note_activity();
    }

    pub(crate) fn set_load_state(&self, is_loading: bool, can_go_back: bool, can_go_forward: bool) {
        self.is_loading.set(is_loading);
        self.can_go_back.set(can_go_back);
        self.can_go_forward.set(can_go_forward);
        self.dirty.set(true);
        self.note_activity();
    }

    pub(crate) fn set_cursor(&self, cursor: CursorStyle) {
        if self.cursor.replace(cursor) != cursor {
            // The cursor is applied while painting, so a repaint has to happen.
            self.dirty.set(true);
            self.note_activity();
        }
    }

    /// Records the text the IME is composing, or clears it when `text` is empty.
    pub(crate) fn set_composition(&self, text: &str) {
        let mut composition = self.composition.borrow_mut();
        composition.clear();
        composition.push_str(text);
        self.note_activity();
    }

    /// The per-character rects CEF reports through `OnImeCompositionRangeChanged`.
    pub(crate) fn set_composition_bounds(&self, bounds: Vec<Bounds<Pixels>>) {
        *self.composition_bounds.borrow_mut() = bounds;
        self.note_activity();
    }

    /// The rect covering `range` of the composition, in the webview's own
    /// coordinate space. Falls back to the whole composition when the range is
    /// out of step with what CEF last reported.
    pub(crate) fn composition_bounds(
        &self,
        range: std::ops::Range<usize>,
    ) -> Option<Bounds<Pixels>> {
        let bounds = self.composition_bounds.borrow();
        let slice = bounds.get(range).filter(|slice| !slice.is_empty());
        let slice = match slice {
            Some(slice) => slice,
            None if !bounds.is_empty() => &bounds[..],
            None => return None,
        };
        slice.iter().copied().reduce(|acc, rect| acc.union(&rect))
    }

    /// Has the pump repaint the application soon, for state kept outside
    /// this struct (see `media`).
    /// Makes this a WebKit page.
    #[cfg(target_os = "macos")]
    pub(crate) fn set_webkit(&self, page: super::webkit::WebKitPage) {
        self.webkit.set(Some(page));
    }

    /// The WebKit page this is, if it is one.
    #[cfg(target_os = "macos")]
    pub(crate) fn webkit(&self) -> Option<super::webkit::WebKitPage> {
        self.webkit.get()
    }

    /// Gives up the WebKit page, for good.
    #[cfg(target_os = "macos")]
    pub(crate) fn take_webkit(&self) -> Option<super::webkit::WebKitPage> {
        self.webkit.take()
    }

    /// Takes in what a WebKit page shows now: its title, its address, and
    /// whether it is loading and can go back or forward. WebKit has no
    /// handler to call with these as Chromium does, so they are looked at
    /// on every pass of the pump, which is cheap, and only a change is
    /// passed on.
    #[cfg(target_os = "macos")]
    pub(crate) fn follow_webkit(&self) {
        let Some(page) = self.webkit.get() else {
            return;
        };
        let now = page.state();
        if now.title != *self.title.borrow() {
            self.set_title(now.title);
        }
        if now.url != *self.url.borrow() && !now.url.is_empty() {
            self.set_url(now.url);
        }
        let before = (
            self.is_loading.get(),
            self.can_go_back.get(),
            self.can_go_forward.get(),
        );
        if before != (now.loading, now.can_go_back, now.can_go_forward) {
            self.set_load_state(now.loading, now.can_go_back, now.can_go_forward);
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn follow_webkit(&self) {}

    pub(crate) fn mark_dirty(&self) {
        self.dirty.set(true);
        self.note_activity();
        super::pump::schedule(0.);
    }
}

/// Extracts `(scheme, host, port)` for `http`/`https` URLs so cross-origin
/// navigation can invalidate stale favicons while same-origin navigation keeps
/// the current icon.
pub(crate) fn favicon_origin_key(url: &str) -> Option<(String, String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if authority.is_empty() {
        return None;
    }
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let end = inner.find(']')?;
        let host = format!("[{}]", inner[..end].to_ascii_lowercase());
        let after = &inner[end + 1..];
        let port = if after.is_empty() {
            default_port
        } else {
            let port_str = after.strip_prefix(':')?;
            if port_str.is_empty() {
                default_port
            } else {
                port_str.parse::<u16>().ok()?
            }
        };
        (host, port)
    } else if let Some((host, port_str)) = authority.split_once(':') {
        let port = if port_str.is_empty() {
            default_port
        } else {
            port_str.parse::<u16>().ok()?
        };
        (host.to_ascii_lowercase(), port)
    } else {
        (authority.to_ascii_lowercase(), default_port)
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme, host, port))
}

/// Sends `Page.setWebLifecycleState` to Chromium and returns whether CEF
/// accepted the DevTools command (non-zero message id).
pub(crate) fn send_web_lifecycle_state(host: &BrowserHost, state: &str) -> bool {
    use cef::{ImplBrowserHost as _, ImplDictionaryValue as _};
    let Some(mut params) = cef::dictionary_value_create() else {
        return false;
    };
    params.set_string(Some(&"state".into()), Some(&state.into()));
    host.execute_dev_tools_method(
        0,
        Some(&"Page.setWebLifecycleState".into()),
        Some(&mut params),
    ) != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, Bounds};

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        }
    }

    #[test]
    fn one_resize_in_flight_at_a_time() {
        let shared = Shared::new("about:blank".into());
        shared.set_layout(bounds(0., 0., 640., 480.), 2., None);
        assert!(shared.take_resize_to_send());
        assert_eq!(shared.reported_size(), size(px(640.), px(480.)));
        assert!(shared.resize_in_flight());

        // The window keeps moving before CEF has painted the first size.
        shared.set_layout(bounds(0., 0., 700., 500.), 2., None);
        assert!(!shared.take_resize_to_send());
        assert_eq!(shared.reported_size(), size(px(640.), px(480.)));

        // A frame at the size in flight, in device pixels, lets the next go.
        shared.frame_arrived(1280, 960);
        assert!(!shared.resize_in_flight());
        assert!(shared.take_resize_to_send());
        assert_eq!(shared.reported_size(), size(px(700.), px(500.)));
    }

    #[test]
    fn a_wrong_size_frame_mid_resize_asks_for_a_fresh_capture() {
        let shared = Shared::new("about:blank".into());
        shared.set_layout(bounds(0., 0., 640., 480.), 2., None);
        assert!(shared.take_resize_to_send());
        // Taken once for the resize itself (nothing captured yet).
        assert!(shared.take_capture_refresh());

        // CEF's capturer still delivers the old size: still in flight, and
        // a fresh capture is wanted.
        shared.frame_arrived(1600, 1200);
        assert!(shared.resize_in_flight());
        assert!(shared.take_capture_refresh());
        assert!(!shared.take_capture_refresh());
    }

    #[test]
    fn no_capture_refresh_without_a_resize() {
        let shared = Shared::new("about:blank".into());
        shared.frame_arrived(800, 600);
        assert!(!shared.take_capture_refresh());
    }

    #[test]
    fn first_layout_is_a_resize() {
        let shared = Shared::new("about:blank".into());
        shared.set_layout(bounds(0., 0., 640., 480.), 1., None);

        assert!(shared.take_resized());
        assert_eq!(shared.view_size(), size(px(640.), px(480.)));
        // Taking it clears it.
        assert!(!shared.take_resized());
    }

    #[test]
    fn sub_pixel_jitter_does_not_resize() {
        let shared = Shared::new("about:blank".into());
        shared.set_layout(bounds(0., 0., 640., 480.), 1., None);
        assert!(shared.take_resized());

        // Layout rounding must not make us call was_resized() every frame.
        shared.set_layout(bounds(0., 0., 640.4, 480.4), 1., None);
        assert!(!shared.take_resized());

        shared.set_layout(bounds(0., 0., 642., 480.), 1., None);
        assert!(shared.take_resized());
    }

    #[test]
    fn moving_without_resizing_updates_bounds_only() {
        let shared = Shared::new("about:blank".into());
        shared.set_layout(bounds(0., 0., 640., 480.), 1., None);
        assert!(shared.take_resized());

        // Scrolling the webview around should not re-lay-out the page.
        shared.set_layout(bounds(100., 50., 640., 480.), 1., None);
        assert!(!shared.take_resized());
        assert_eq!(shared.bounds().origin, point(px(100.), px(50.)));
    }

    #[test]
    fn scale_factor_change_is_a_resize() {
        let shared = Shared::new("about:blank".into());
        shared.set_layout(bounds(0., 0., 640., 480.), 1., None);
        assert!(shared.take_resized());

        // Dragging the window to a Retina display has to reach CEF.
        shared.set_layout(bounds(0., 0., 640., 480.), 2., None);
        assert!(shared.take_resized());
        assert_eq!(shared.scale_factor(), 2.);
    }

    #[test]
    fn zero_sized_layout_is_clamped() {
        let shared = Shared::new("about:blank".into());
        // A collapsed element must not ask CEF for a zero-sized view.
        shared.set_layout(bounds(0., 0., 0., 0.), 1., None);

        assert_eq!(shared.view_size(), size(px(1.), px(1.)));
    }

    #[test]
    fn cursor_only_dirties_on_change() {
        let shared = Shared::new("about:blank".into());
        shared.take_dirty();

        shared.set_cursor(CursorStyle::PointingHand);
        assert!(shared.take_dirty());
        assert_eq!(shared.cursor(), CursorStyle::PointingHand);

        // CEF reports the cursor on every move; repeats must not force repaints.
        shared.set_cursor(CursorStyle::PointingHand);
        assert!(!shared.take_dirty());
    }

    #[test]
    fn edits_only_invalidate_a_close_acknowledged_in_this_document() {
        let shared = Shared::new("about:blank".into());
        shared.note_document_edit();
        assert!(!shared.needs_close_confirmation());
        shared.note_close_agreement();
        assert!(!shared.needs_close_confirmation());
        shared.note_document_edit();
        assert!(shared.needs_close_confirmation());
        shared.note_document_edit();
        assert!(shared.needs_close_confirmation());
        shared.reset_close_consent();
        shared.note_document_edit();
        assert!(!shared.needs_close_confirmation());
    }

    #[test]
    fn title_and_url_track_the_page() {
        let shared = Shared::new("https://example.com/".into());
        assert_eq!(shared.url(), "https://example.com/");
        assert_eq!(shared.title(), "");

        shared.set_title("Example".into());
        shared.set_url("https://example.com/next".into());
        assert_eq!(shared.title(), "Example");
        assert_eq!(shared.url(), "https://example.com/next");
        assert!(shared.take_dirty());
    }

    #[test]
    fn favicon_origin_key_normalizes_http_https_and_ipv6() {
        assert_eq!(
            favicon_origin_key("HTTPS://Example.COM/path?a=1#frag"),
            Some(("https".into(), "example.com".into(), 443))
        );
        assert_eq!(
            favicon_origin_key("http://example.com:8080/"),
            Some(("http".into(), "example.com".into(), 8080))
        );
        assert_eq!(
            favicon_origin_key("https://[2001:DB8::1]:8443/app"),
            Some(("https".into(), "[2001:db8::1]".into(), 8443))
        );
        assert_eq!(
            favicon_origin_key("https://[::1]/"),
            Some(("https".into(), "[::1]".into(), 443))
        );
        assert_eq!(favicon_origin_key("about:blank"), None);
        assert_eq!(favicon_origin_key("file:///tmp/a.html"), None);
    }

    #[test]
    fn cross_origin_set_url_clears_favicon_and_invalidates_stale_ticket() {
        let shared = Shared::new("https://google.com/search?q=test".into());
        let old_ticket = shared.next_favicon_request();
        shared.set_favicon(old_ticket, Some(cpu_frame(2, 2)));
        assert!(shared.favicon().is_some());
        assert_eq!(shared.favicon_version(), 1);

        // Same-origin navigation preserves the icon and version.
        shared.set_url("https://GOOGLE.com:443/images".into());
        assert!(shared.favicon().is_some());
        assert_eq!(shared.favicon_version(), 1);

        // Cross-origin navigation clears the icon, bumps version, and invalidates old tickets.
        shared.set_url("https://example.com/".into());
        assert!(shared.favicon().is_none());
        assert_eq!(shared.favicon_version(), 2);

        // A late download from the previous page is ignored.
        shared.set_favicon(old_ticket, Some(cpu_frame(2, 2)));
        assert!(shared.favicon().is_none());
        assert_eq!(shared.favicon_version(), 2);

        // Explicit None from the new page still bumps version.
        let new_ticket = shared.next_favicon_request();
        shared.set_favicon(new_ticket, None);
        assert!(shared.favicon().is_none());
        assert_eq!(shared.favicon_version(), 3);
    }

    #[test]
    fn load_state_round_trips() {
        let shared = Shared::new("about:blank".into());
        assert!(!shared.is_loading());
        assert!(!shared.can_go_back());

        shared.set_load_state(true, true, false);
        assert!(shared.is_loading());
        assert!(shared.can_go_back());
        assert!(!shared.can_go_forward());
        assert!(shared.take_dirty());
    }

    #[test]
    fn replacing_a_cpu_frame_hands_back_the_old_one() {
        let shared = Shared::new("about:blank".into());
        let first = cpu_frame(2, 2);
        let second = cpu_frame(2, 2);

        shared.put_frame(Frame::Cpu(first.clone()));
        // Nothing to release yet: gpui never saw a previous frame.
        assert!(shared.take_stale_cpu_frames().is_empty());

        shared.put_frame(Frame::Cpu(second));
        // The old texture has to come back so it can leave gpui's cache.
        let stale = shared.take_stale_cpu_frames();
        assert_eq!(stale.len(), 1);
        assert!(Arc::ptr_eq(&stale[0], &first));
        assert!(shared.take_stale_cpu_frames().is_empty());
    }

    #[test]
    fn the_popup_is_only_drawn_while_it_is_showing() {
        let shared = Shared::new("about:blank".into());
        shared.put_popup_frame(Frame::Cpu(cpu_frame(4, 4)));
        shared.set_popup_rect(bounds(10., 20., 100., 200.));

        // CEF paints the popup layer before it announces it, so a frame alone
        // must not put a stray dropdown on screen.
        assert!(shared.with_popup(|popup| popup.is_none()));

        shared.set_popup_visible(true);
        let rect = shared.with_popup(|popup| popup.map(|(_, rect)| rect));
        assert_eq!(rect, Some(bounds(10., 20., 100., 200.)));
    }

    #[test]
    fn hiding_the_popup_releases_its_texture() {
        let shared = Shared::new("about:blank".into());
        let frame = cpu_frame(4, 4);
        shared.put_popup_frame(Frame::Cpu(frame.clone()));
        shared.set_popup_visible(true);
        shared.take_stale_cpu_frames();

        shared.set_popup_visible(false);

        // Otherwise the dropdown would stay on screen after it closed, and its
        // texture would leak in gpui's cache.
        assert!(shared.with_popup(|popup| popup.is_none()));
        let stale = shared.take_stale_cpu_frames();
        assert_eq!(stale.len(), 1);
        assert!(Arc::ptr_eq(&stale[0], &frame));
    }

    #[test]
    fn osr_active_reflects_activity_loading_and_resize() {
        let shared = Shared::new("about:blank".into());
        // Fresh view starts active.
        assert!(shared.osr_active());

        // Once the activity window has elapsed, an idle view drops to quiescent.
        let expired = std::time::Instant::now()
            .checked_sub(Shared::OSR_ACTIVE_WINDOW + std::time::Duration::from_millis(50))
            .unwrap();
        shared.last_activity.0.set(expired);
        assert!(!shared.osr_active());

        // Loading keeps it active even if last_activity is old.
        shared.is_loading.set(true);
        assert!(shared.osr_active());
        shared.is_loading.set(false);
        assert!(!shared.osr_active());

        // A paint wakes it back up.
        shared.put_frame(Frame::Cpu(cpu_frame(2, 2)));
        assert!(shared.osr_active());

        // A resize in flight also keeps it active even after the window expires.
        shared.set_layout(bounds(0., 0., 640., 480.), 1., None);
        assert!(shared.take_resize_to_send());
        shared.last_activity.0.set(expired);
        assert!(shared.osr_active());
    }

    #[test]
    fn console_log_ring_buffer_caps_at_200_and_preserves_order() {
        let shared = Shared::new("https://example.com/".into());
        for i in 0..250 {
            shared.push_console_log(
                "log",
                format!("msg-{i}"),
                "https://example.com/app.js".into(),
                i,
            );
        }

        let entries = shared.console_logs(false, 500);
        assert_eq!(entries.len(), 200);
        assert_eq!(entries.first().unwrap().text, "msg-50");
        assert_eq!(entries.first().unwrap().line, 50);
        assert_eq!(entries.last().unwrap().text, "msg-249");
        assert_eq!(entries.last().unwrap().line, 249);
        assert!(entries.iter().all(|e| e.timestamp > 0.0));
    }

    #[test]
    fn console_log_limit_and_clear() {
        let shared = Shared::new("https://example.com/".into());
        for i in 0..5 {
            shared.push_console_log("warning", format!("warn-{i}"), "app.js".into(), i + 1);
        }

        let tail = shared.console_logs(false, 2);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].text, "warn-3");
        assert_eq!(tail[1].text, "warn-4");
        assert_eq!(tail[0].level, "warning");

        // Non-clearing read kept all 5 entries intact.
        let cleared = shared.console_logs(true, 3);
        assert_eq!(cleared.len(), 3);
        assert_eq!(cleared[0].text, "warn-2");
        assert_eq!(cleared[2].text, "warn-4");

        // Clearing read emptied the buffer.
        assert!(shared.console_logs(false, 10).is_empty());

        // limit == 0 with clear == true still drains the buffer.
        shared.push_console_log("error", "boom".into(), "app.js".into(), 9);
        assert!(shared.console_logs(true, 0).is_empty());
        assert!(shared.console_logs(false, 10).is_empty());
    }

    #[test]
    fn screen_metrics_defaults_and_headless_menu_bar_inset() {
        let rect_pair = |(a, b): (Rect, Rect)| (ScreenRect::from(a), ScreenRect::from(b));
        let shared = Shared::new("about:blank".into());
        assert_eq!(
            rect_pair(shared.screen_rects()),
            (
                ScreenRect {
                    x: 0,
                    y: 0,
                    width: 1440,
                    height: 900,
                },
                ScreenRect {
                    x: 0,
                    y: 25,
                    width: 1440,
                    height: 875,
                },
            )
        );

        // Headless / virtual display where avail == full gets a 25px menu bar inset.
        let full = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert!(shared.set_screen_metrics(Some((full.into(), full.into())), None));
        assert_eq!(
            rect_pair(shared.screen_rects()),
            (
                full,
                ScreenRect {
                    x: 0,
                    y: 25,
                    width: 1920,
                    height: 1055,
                },
            )
        );
        // Repeating the same metrics reports no change.
        assert!(!shared.set_screen_metrics(Some((full.into(), full.into())), None));

        // Explicit distinct available rect is preserved verbatim.
        let avail = ScreenRect {
            x: 0,
            y: 37,
            width: 1920,
            height: 1003,
        };
        assert!(shared.set_screen_metrics(Some((full.into(), avail.into())), None));
        assert_eq!(rect_pair(shared.screen_rects()), (full, avail));

        // Non-positive rects are ignored.
        let empty = ScreenRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        assert!(!shared.set_screen_metrics(Some((empty.into(), empty.into())), Some(empty.into())));
        assert_eq!(rect_pair(shared.screen_rects()), (full, avail));
    }

    #[test]
    fn window_screen_rect_fallback_and_chrome_floor() {
        let shared = Shared::new("about:blank".into());
        shared.set_layout(bounds(12., 48., 1280., 720.), 2., None);

        // Before GPUI paints window bounds, synthesize authentic non-zero origin and chrome.
        assert_eq!(
            ScreenRect::from(shared.window_screen_rect()),
            ScreenRect {
                x: 80,
                y: 60,
                width: 1280,
                height: 764,
            }
        );

        // When GPUI window bounds equal view bounds, ensure >= 28px chrome height.
        let equal_win = ScreenRect {
            x: 100,
            y: 50,
            width: 1280,
            height: 720,
        };
        assert!(shared.set_screen_metrics(None, Some(equal_win.into())));
        assert_eq!(
            ScreenRect::from(shared.window_screen_rect()),
            ScreenRect {
                x: 100,
                y: 50,
                width: 1280,
                height: 748,
            }
        );

        // When GPUI window bounds already include >= 28px chrome, preserve them.
        let tall_win = ScreenRect {
            x: 100,
            y: 50,
            width: 1320,
            height: 800,
        };
        assert!(shared.set_screen_metrics(None, Some(tall_win.into())));
        assert_eq!(ScreenRect::from(shared.window_screen_rect()), tall_win);
    }

    #[test]
    fn screen_point_combines_window_and_view_origins() {
        let shared = Shared::new("about:blank".into());
        shared.set_layout(bounds(24., 52., 1200., 700.), 2., None);
        shared.set_screen_metrics(
            None,
            Some(Rect {
                x: 100,
                y: 40,
                width: 1248,
                height: 780,
            }),
        );

        assert_eq!(shared.screen_point(10, 15), (134, 107));
    }

    #[test]
    fn frozen_defaults_false_and_toggles() {
        let shared = Shared::new("about:blank".into());
        assert!(!shared.is_frozen());
        shared.set_frozen(true);
        assert!(shared.is_frozen());
        shared.set_frozen(false);
        assert!(!shared.is_frozen());
    }

    #[test]
    fn hidden_defaults_false_and_toggles() {
        let shared = Shared::new("about:blank".into());
        assert!(!shared.is_hidden());
        shared.set_hidden(true);
        assert!(shared.is_hidden());
        shared.set_hidden(false);
        assert!(!shared.is_hidden());
    }

    #[test]
    fn freeze_refuses_visible_page_and_does_not_apply_lifecycle() {
        let shared = Shared::new("about:blank".into());
        let mut called = false;
        assert!(!shared.transition_freeze(|| {
            called = true;
            true
        }));
        assert!(!called);
        assert!(!shared.is_frozen());
    }

    #[test]
    fn freeze_succeeds_only_when_hidden_and_not_already_frozen() {
        let shared = Shared::new("about:blank".into());
        shared.set_hidden(true);

        let mut calls = 0;
        assert!(shared.transition_freeze(|| {
            calls += 1;
            true
        }));
        assert_eq!(calls, 1);
        assert!(shared.is_frozen());

        // Second freeze while already frozen is a no-op.
        assert!(!shared.transition_freeze(|| {
            calls += 1;
            true
        }));
        assert_eq!(calls, 1);
        assert!(shared.is_frozen());
    }

    #[test]
    fn freeze_failure_leaves_frozen_false() {
        let shared = Shared::new("about:blank".into());
        shared.set_hidden(true);
        assert!(!shared.transition_freeze(|| false));
        assert!(!shared.is_frozen());
    }

    #[test]
    fn showing_frozen_page_unfreezes_and_blocks_refreeze_until_hidden_again() {
        let shared = Shared::new("about:blank".into());
        shared.transition_hidden(true, || panic!("hiding must not unfreeze"));
        assert!(shared.is_hidden());
        assert!(shared.transition_freeze(|| true));
        assert!(shared.is_frozen());

        let mut active_calls = 0;
        shared.transition_hidden(false, || {
            // Frozen state must already be cleared before notifying Chromium.
            assert!(!shared.is_frozen());
            active_calls += 1;
        });
        assert_eq!(active_calls, 1);
        assert!(!shared.is_hidden());
        assert!(!shared.is_frozen());

        // Unfreezing again when already active is a no-op.
        shared.transition_unfreeze(|| active_calls += 1);
        assert_eq!(active_calls, 1);

        // Cannot freeze again while visible.
        assert!(!shared.transition_freeze(|| true));
        assert!(!shared.is_frozen());

        // Once hidden again, freezing succeeds.
        shared.transition_hidden(true, || active_calls += 1);
        assert_eq!(active_calls, 1);
        assert!(shared.transition_freeze(|| true));
        assert!(shared.is_frozen());
    }

    #[test]
    fn windowed_show_defers_unfreeze_until_after_native_unhide() {
        let shared = Shared::new("about:blank".into());
        shared.queue_windowed_hidden(true);
        assert!(shared.is_hidden());
        assert_eq!(shared.native_hidden_pending(), Some(true));
        assert!(!shared.pending_unfreeze());

        assert!(shared.transition_freeze(|| true));
        assert!(shared.is_frozen());

        shared.queue_windowed_hidden(false);
        assert!(!shared.is_hidden());
        assert!(!shared.is_frozen());
        assert!(shared.pending_unfreeze());
        assert_eq!(shared.native_hidden_pending(), Some(false));
        assert!(shared.has_pending_native());

        // Consuming pending_unfreeze happens once after [NSView setHidden:NO].
        assert!(shared.take_pending_unfreeze());
        assert!(!shared.take_pending_unfreeze());
    }

    #[test]
    fn windowed_hide_cancels_pending_unfreeze() {
        let shared = Shared::new("about:blank".into());
        shared.queue_windowed_hidden(true);
        assert!(shared.transition_freeze(|| true));

        shared.queue_windowed_hidden(false);
        assert!(shared.pending_unfreeze());

        shared.queue_windowed_hidden(true);
        assert!(shared.is_hidden());
        assert!(!shared.pending_unfreeze());
        assert_eq!(shared.native_hidden_pending(), Some(true));
    }

    #[test]
    fn occlusion_transition_triggers_only_on_occluded_to_visible() {
        let shared = Shared::new("about:blank".into());
        // Initial visible state does not fire a recovery wake.
        assert!(!shared.record_occlusion_transition(true));
        // Becoming occluded does not fire a recovery wake.
        assert!(!shared.record_occlusion_transition(false));
        // Staying occluded does not fire a recovery wake.
        assert!(!shared.record_occlusion_transition(false));
        // Returning from occluded to visible triggers exactly once.
        assert!(shared.record_occlusion_transition(true));
        assert!(!shared.record_occlusion_transition(true));
    }

    #[test]
    fn request_native_wake_marks_native_dirty() {
        let shared = Shared::new("about:blank".into());
        assert!(!shared.native_wake_pending());
        shared.request_native_wake();
        assert!(shared.native_wake_pending());
        assert!(shared.has_pending_native());
    }

    #[test]
    fn release_osr_buffers_clears_frames_and_marks_dirty_for_cpu_frames() {
        let shared = Shared::new("about:blank".into());
        let view_frame = cpu_frame(4, 4);
        let popup_frame = cpu_frame(2, 2);
        shared.put_frame(Frame::Cpu(view_frame.clone()));
        shared.put_popup_frame(Frame::Cpu(popup_frame.clone()));
        shared.set_popup_visible(true);
        assert!(shared.take_dirty());

        shared.release_osr_buffers();

        assert!(shared.with_frame(|f| f.is_none()));
        assert!(shared.with_popup(|p| p.is_none()));
        assert!(shared.take_dirty());
        let stale = shared.take_stale_cpu_frames();
        assert_eq!(stale.len(), 2);
        assert!(Arc::ptr_eq(&stale[0], &view_frame));
        assert!(Arc::ptr_eq(&stale[1], &popup_frame));
    }

    #[test]
    fn release_osr_buffers_without_cpu_frames_does_not_mark_dirty() {
        let shared = Shared::new("about:blank".into());
        assert!(!shared.take_dirty());
        shared.release_osr_buffers();
        assert!(!shared.take_dirty());
        assert!(shared.take_stale_cpu_frames().is_empty());
    }

    #[test]
    fn replacing_multiple_cpu_frames_before_drain_keeps_every_stale_frame() {
        let shared = Shared::new("about:blank".into());
        let first = cpu_frame(2, 2);
        let second = cpu_frame(2, 2);
        let third = cpu_frame(2, 2);
        let popup_first = cpu_frame(3, 3);
        let popup_second = cpu_frame(3, 3);

        // Multiple view and popup paints arrive before the next pump tick drains them.
        shared.put_frame(Frame::Cpu(first.clone()));
        shared.put_frame(Frame::Cpu(second.clone()));
        shared.put_frame(Frame::Cpu(third));
        shared.put_popup_frame(Frame::Cpu(popup_first.clone()));
        shared.put_popup_frame(Frame::Cpu(popup_second.clone()));
        shared.set_popup_visible(false);

        let stale = shared.take_stale_cpu_frames();
        assert_eq!(stale.len(), 4);
        assert!(Arc::ptr_eq(&stale[0], &first));
        assert!(Arc::ptr_eq(&stale[1], &second));
        assert!(Arc::ptr_eq(&stale[2], &popup_first));
        assert!(Arc::ptr_eq(&stale[3], &popup_second));
        assert!(shared.take_stale_cpu_frames().is_empty());
    }

    fn cpu_frame(width: u32, height: u32) -> Arc<RenderImage> {
        let buffer = image::ImageBuffer::from_pixel(width, height, image::Rgba([0u8, 0, 0, 255]));
        Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
    }
}
