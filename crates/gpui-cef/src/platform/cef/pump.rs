//! The timer that drives CEF's message loop.
//!
//! # Why not gpui's executor
//!
//! The first attempt ran the pump on `cx.spawn` plus
//! `background_executor().timer()`. When the app is idle, gpui's foreground
//! executor barely makes progress — measured at one tick every one to five
//! seconds. CEF only advances here, so at that rate a page never even finishes
//! loading.
//!
//! Worse, the dependency is circular: the pump does not run, so CEF produces no
//! frames, so gpui does not repaint, so the executor does not run, so the pump
//! does not run.
//!
//! So this bypasses gpui and installs a `CFRunLoopTimer` directly on the main
//! thread's run loop. It is registered in `kCFRunLoopCommonModes`, so it keeps
//! ticking while the run loop is nested — during a window resize, for instance.
//!
//! Because the callback comes straight from the run loop, nobody is borrowing
//! gpui's `App` at that moment. That matters: `do_message_loop_work()` runs
//! Chromium tasks, and gpui's paint callbacks can re-enter from inside them.
//!
//! # One timer for the whole process
//!
//! `do_message_loop_work()` drives all of CEF, not one browser, so there is a
//! single timer per process and webviews register with it. A timer per webview
//! would pump CEF once per webview per tick, which is pure waste as soon as an
//! app shows more than one.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    },
};

use gpui::{AnyWindowHandle, AppContext as _, AsyncApp, WeakEntity};

use super::{
    native::{LooseView, NativeView},
    shared::Shared,
    Webview,
};

/// How often to drive CEF, in seconds. Roughly 60fps.
const INTERVAL: f64 = 1. / 60.;

/// How often to send off-screen begin-frames once a page is quiescent (not
/// resizing, not loading, and no recent paint/input activity). Low enough to
/// avoid pinning the GPU at 60Hz while still letting background timers / rAF
/// wake promptly.
const OSR_IDLE_INTERVAL: f64 = 0.125;

/// How often to drive CEF once nothing has happened for [`IDLE_AFTER`]. With
/// `external_message_pump`, Chromium asks for the pump through
/// `on_schedule_message_pump_work` whenever it has work, delayed work
/// included, and what Orbit queues for the pump asks too, so an idle browser
/// needs the regular tick only as a safety net. Waking 60 times a second for
/// nothing costs battery all day. 30Hz is what CEF's own reference pump
/// (cefclient's `MainMessageLoopExternalPump`, `kMaxTimerDelay`) waits at
/// most between calls, so this goes no further than CEF itself does.
const IDLE_INTERVAL: f64 = 1. / 30.;

/// The idle tick while no window of the app is on screen at all (every window
/// fully occluded, minimized, or parked in Stage Manager). App Nap is kept off
/// for the pump (BUG-058), so without this the 30Hz safety net would run all
/// day in the background (BUG-061). Nothing waits on it: Chromium's own
/// requests and Orbit's queued work still pull the tick in through
/// [`schedule`] (see [`idle_fire_date`]).
const BACKGROUND_IDLE_INTERVAL: f64 = 1.;

/// The idle tick for an app that is or is not on screen.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn idle_interval(on_screen: bool) -> f64 {
    if on_screen {
        IDLE_INTERVAL
    } else {
        BACKGROUND_IDLE_INTERVAL
    }
}

/// The idle tick's fire date: `idle` after `now`, or sooner when a request
/// made through [`schedule`] and not yet served is due first. `requested` is
/// the earliest such request, or infinity for none; one already due brings
/// the next tick to `now`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn idle_fire_date(now: f64, idle: f64, requested: f64) -> f64 {
    (now + idle).min(requested.max(now))
}

/// The longest delay [`schedule`] passes on. On macOS the idle tick can be as
/// slow as [`BACKGROUND_IDLE_INTERVAL`], and the driver remembers each request
/// so the slow tick still comes when asked. Elsewhere the idle tick never goes
/// past [`IDLE_INTERVAL`], so a longer delay would change nothing.
const MAX_REQUEST_DELAY: f64 = if cfg!(target_os = "macos") {
    BACKGROUND_IDLE_INTERVAL
} else {
    IDLE_INTERVAL
};

/// How long after the last sign of work the pump keeps its full pace.
const IDLE_AFTER: f64 = 1.;

fn now_secs() -> f64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

/// When work was last asked for, as monotonic seconds since [`now_secs`]
/// initialized. Written from any thread by [`schedule`].
static LAST_WORK: AtomicU64 = AtomicU64::new(0);

fn note_work(now: f64) {
    LAST_WORK.store(now.to_bits(), Ordering::Release);
}

fn last_work() -> f64 {
    f64::from_bits(LAST_WORK.load(Ordering::Acquire))
}

/// How often to drive CEF while it owes a frame for a resize. Chromium needs
/// several begin-frames to get a new size through layout, commit and draw;
/// pumping them quickly gets the frame out in a few milliseconds instead of
/// three or four display frames.
///
/// Faster than this (4ms was tried) wedges Chromium's frame scheduler: it stops
/// producing frames altogether while the window keeps resizing.
const CATCH_UP_INTERVAL: f64 = 0.008;

/// Gets rid of a closed page's native view on the next tick.
pub(crate) fn dispose(view: NativeView) {
    DISPOSALS.with(|disposals| disposals.borrow_mut().push(Disposal::Wrapped(view)));
    schedule(0.);
}

/// Takes a closed page's view out of its window on the next tick, for a page
/// whose view was never wrapped, or whose wrapper has already gone (see
/// `LifeSpanHandler::do_close`).
pub(crate) fn dispose_loose(view: LooseView) {
    DISPOSALS.with(|disposals| disposals.borrow_mut().push(Disposal::Loose(view)));
    schedule(0.);
}

/// A view to get rid of. In the order they came: a wrapper's own disposal
/// comes before a loose hold on the same view.
enum Disposal {
    Wrapped(NativeView),
    Loose(LooseView),
}

/// Runs the pump after `delay` seconds instead of waiting for its next regular
/// tick. Safe to call from any thread.
///
/// CEF says through `on_schedule_message_pump_work` when it has work, and a
/// resize wants handling right away: each hop that waits for the regular
/// 16ms tick shows up as the page lagging behind the window edge.
pub(crate) fn schedule(delay: f64) {
    let delay = delay.clamp(0., MAX_REQUEST_DELAY);
    if delay <= INTERVAL {
        note_work(now_secs());
    }
    driver::schedule(delay);
}

/// Hears what happens to the browser as a whole, from the pump.
pub(crate) type RuntimeListener = Box<dyn FnMut(crate::RuntimeEvent)>;

/// Queues `event` for the runtime's listener. CEF calls in from inside its
/// own message loop, where running application code is not safe, so it waits
/// for the pump like everything else.
pub(crate) fn post(event: crate::RuntimeEvent) {
    RUNTIME_EVENTS.with(|events| events.borrow_mut().push(event));
    schedule(0.);
}

pub(crate) fn set_runtime_listener(listener: RuntimeListener) {
    RUNTIME_LISTENER.with(|slot| *slot.borrow_mut() = Some(listener));
    if RUNTIME_EVENTS.with(|events| !events.borrow().is_empty()) {
        schedule(0.);
    }
}

/// The application, for checking on gpui after a caught panic when no page
/// is open. Set when the runtime starts.
pub(crate) fn set_app(cx: AsyncApp) {
    #[cfg(target_os = "linux")]
    driver::set_executor(cx.foreground_executor().clone());
    APP.with(|slot| *slot.borrow_mut() = Some(cx));
}

/// Where the process is on its way out. See [`begin_quit`].
#[derive(Clone, Copy, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Quit {
    Running,
    /// Every browser has been told to close; waiting for them to finish.
    Closing {
        since: f64,
    },
    /// CEF is shut down, and the pump must leave it alone.
    Done,
}

/// How long to wait for browsers to close before shutting down regardless, in
/// seconds. A hung renderer must not be able to keep the app from quitting.
const QUIT_TIMEOUT: f64 = 3.;

/// Starts closing every browser, for quitting. The pump takes it from there,
/// shutting CEF down once they have gone and calling `finished`.
///
/// It has to be the pump: gpui's own quit path exits the process from inside
/// `applicationWillTerminate`, without returning to `main`, so `cef_shutdown`
/// there would never run. Cookies and history would then not be flushed, and
/// the profile lock would stay behind.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn begin_quit(finished: fn()) {
    QUIT_FINISHED.with(|slot| slot.set(Some(finished)));
    QUIT.with(|quit| {
        if quit.get() == Quit::Running {
            quit.set(Quit::Closing { since: now_secs() });
        }
    });
    if PUMP.with(|slot| slot.borrow().is_none()) {
        // Nothing ever opened: nothing to wait for.
        finish_quit();
    }
    schedule(0.);
}

/// Whether the pump has finished with CEF, and the process can go.
pub(crate) fn quit_finished() -> bool {
    QUIT.with(|quit| quit.get() == Quit::Done)
}

fn finish_quit() {
    if QUIT.with(|quit| quit.replace(Quit::Done)) == Quit::Done {
        return;
    }
    log::info!("shutting CEF down");
    cef::shutdown();
    SHUT_DOWN.store(true, Ordering::SeqCst);
    if let Some(finished) = QUIT_FINISHED.with(|slot| slot.take()) {
        finished();
    }
}

/// Whether CEF has been shut down already.
pub(crate) fn is_shut_down() -> bool {
    SHUT_DOWN.load(Ordering::SeqCst)
}

static SHUT_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    static IN_TICK: Cell<bool> = const { Cell::new(false) };
    static REENTRANCY_PENDING: Cell<bool> = const { Cell::new(false) };
    static QUIT: Cell<Quit> = const { Cell::new(Quit::Running) };
    static QUIT_FINISHED: Cell<Option<fn()>> = const { Cell::new(None) };
    static RUNTIME_EVENTS: RefCell<Vec<crate::RuntimeEvent>> = const { RefCell::new(Vec::new()) };
    static RUNTIME_LISTENER: RefCell<Option<RuntimeListener>> = const { RefCell::new(None) };
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };

    /// Native views of closed pages, to get rid of from the pump. AppKit calls
    /// on them run Chromium code, which must not happen from inside gpui, and
    /// a closing page may no longer have a pump registration of its own.
    static DISPOSALS: RefCell<Vec<Disposal>> = const { RefCell::new(Vec::new()) };

    /// The one timer, created on first use and left running for the life of the
    /// process. CEF still needs pumping for its own housekeeping after the last
    /// webview goes away.
    static PUMP: RefCell<Option<Pump>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct View {
    id: u64,
    shared: Rc<Shared>,
    media: Rc<super::media::MediaState>,
    page: Rc<super::page::PageState>,
    /// On the shared-texture path, frame production has to be driven from here.
    accelerated: bool,
    webview: WeakEntity<Webview>,
    /// The window the webview was made in, for handing it shortcuts and
    /// focus until it is first laid out (see `Shared::window`).
    window: AnyWindowHandle,
    cx: AsyncApp,
}

#[derive(Default)]
struct PumpState {
    next_id: Cell<u64>,
    views: RefCell<Vec<View>>,
}

struct Pump {
    _driver: driver::Handle,
    state: Rc<PumpState>,
}

/// Keeps one webview registered with the pump; unregisters on drop.
pub(crate) struct Registration {
    id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let id = self.id;
        PUMP.with(|slot| {
            // The pump never borrows this slot from inside the tick, but stay
            // defensive: failing to unregister is better than a panic on drop.
            if let Ok(slot) = slot.try_borrow() {
                if let Some(pump) = slot.as_ref() {
                    if let Ok(mut views) = pump.state.views.try_borrow_mut() {
                        views.retain(|view| view.id != id);
                    }
                }
            }
        });
    }
}

/// The windowed page whose view holds `view`, the view with the keyboard.
/// For AppKit's key handling, which runs outside the pump and outside gpui.
#[cfg(target_os = "macos")]
pub(crate) fn page_holding(view: &objc2::runtime::AnyObject) -> Option<Rc<Shared>> {
    PUMP.with(|slot| {
        let slot = slot.try_borrow().ok()?;
        let views = slot.as_ref()?.state.views.try_borrow().ok()?;
        views
            .iter()
            .find(|registered| registered.shared.page_holds(view))
            .map(|registered| registered.shared.clone())
    })
}

/// Starts the pump, for work CEF has to do before any webview exists.
pub(crate) fn ensure_running() {
    PUMP.with(|slot| {
        slot.borrow_mut().get_or_insert_with(Pump::start);
    });
}

/// Registers a webview with the process-wide pump, starting it if needed.
pub(crate) fn register(
    shared: Rc<Shared>,
    media: Rc<super::media::MediaState>,
    page: Rc<super::page::PageState>,
    accelerated: bool,
    webview: WeakEntity<Webview>,
    window: AnyWindowHandle,
    cx: AsyncApp,
) -> Registration {
    PUMP.with(|slot| {
        let mut slot = slot.borrow_mut();
        let pump = slot.get_or_insert_with(Pump::start);

        let id = pump.state.next_id.get();
        pump.state.next_id.set(id + 1);
        pump.state.views.borrow_mut().push(View {
            id,
            shared,
            media,
            page,
            accelerated,
            webview,
            window,
            cx,
        });

        Registration { id }
    })
}

impl Pump {
    fn start() -> Self {
        let state = Rc::new(PumpState::default());
        let driver = driver::start(&state);
        Self {
            _driver: driver,
            state,
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn run_tick() {
    let state = PUMP.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|slot| slot.as_ref().map(|pump| Rc::clone(&pump.state)))
    });
    if let Some(state) = state {
        tick(&state);
    }
}

#[cfg(target_os = "macos")]
mod driver {
    use std::{
        ffi::c_void,
        rc::Rc,
        sync::atomic::{AtomicPtr, AtomicU64, Ordering},
    };

    use core_foundation::{
        base::TCFType,
        date::CFAbsoluteTimeGetCurrent,
        runloop::{
            kCFRunLoopCommonModes, CFRunLoop, CFRunLoopGetMain, CFRunLoopTimer,
            CFRunLoopTimerContext, CFRunLoopTimerGetNextFireDate, CFRunLoopTimerRef,
            CFRunLoopTimerSetNextFireDate, CFRunLoopWakeUp,
        },
    };

    use super::{
        idle_fire_date, idle_interval, last_work, note_work, now_secs, tick, PumpState, IDLE_AFTER,
        INTERVAL,
    };

    /// Whether any window of the app is at least partly visible, from
    /// `-[NSApplication occlusionState]`. Assumes it is when that cannot be
    /// read, so a failure only costs the old 30Hz.
    fn app_on_screen() -> bool {
        const NS_APPLICATION_OCCLUSION_STATE_VISIBLE: usize = 1 << 1;
        let Some(class) = objc2::runtime::AnyClass::get(c"NSApplication") else {
            return true;
        };
        // SAFETY: on the main thread (the pump's timer runs there), with
        // `NSApp` created before CEF started.
        unsafe {
            let app: *mut objc2::runtime::AnyObject = objc2::msg_send![class, sharedApplication];
            if app.is_null() {
                return true;
            }
            let state: usize = objc2::msg_send![app, occlusionState];
            state & NS_APPLICATION_OCCLUSION_STATE_VISIBLE != 0
        }
    }

    /// The pump's timer, so it can be pulled forward from any thread. Set once
    /// when the pump starts; the timer lives for the rest of the process.
    static TIMER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    /// The earliest tick asked for through [`schedule`] and not yet served,
    /// as a `CFAbsoluteTime`; infinity for none. Kept even when the request
    /// did not move the timer: one for later than the next regular tick
    /// leaves the timer alone, and the slow idle tick must still come no
    /// later than it asked. A request made during a tick, CEF's own for more
    /// work included, must not be pushed out by that tick's slow-down either.
    static REQUESTED: AtomicU64 = AtomicU64::new(f64::INFINITY.to_bits());

    fn note_request(wanted: f64) {
        let _ = REQUESTED.fetch_update(Ordering::AcqRel, Ordering::Acquire, |bits| {
            (wanted < f64::from_bits(bits)).then_some(wanted.to_bits())
        });
    }

    /// Forgets the requests that a tick starting at `now` serves.
    fn served_requests(now: f64) {
        let _ = REQUESTED.fetch_update(Ordering::AcqRel, Ordering::Acquire, |bits| {
            (f64::from_bits(bits) <= now).then_some(f64::INFINITY.to_bits())
        });
    }

    pub(super) struct Handle {
        _timer: CFRunLoopTimer,
    }

    pub(super) fn start(state: &Rc<PumpState>) -> Handle {
        let mut context = CFRunLoopTimerContext {
            version: 0,
            info: Rc::as_ptr(state) as *mut c_void,
            retain: None,
            release: None,
            copyDescription: None,
        };

        let now = unsafe { CFAbsoluteTimeGetCurrent() };
        let timer = CFRunLoopTimer::new(now + INTERVAL, INTERVAL, 0, 0, on_tick, &mut context);

        unsafe {
            CFRunLoop::get_main().add_timer(&timer, kCFRunLoopCommonModes);
        }
        TIMER.store(
            timer.as_concrete_TypeRef() as *mut c_void,
            Ordering::Release,
        );

        Handle { _timer: timer }
    }

    pub(super) fn schedule(delay: f64) {
        let timer = TIMER.load(Ordering::Acquire) as CFRunLoopTimerRef;
        if timer.is_null() {
            return;
        }
        // SAFETY: the timer is never released, and CFRunLoop's timer and wake-up
        // calls are thread-safe.
        unsafe {
            let now = CFAbsoluteTimeGetCurrent();
            let wanted = now + delay;
            note_request(wanted);
            // Only ever pull the tick earlier. CEF asks constantly, and pushing
            // the fire date out on every request postpones the tick indefinitely:
            // CEF then stops painting until it goes quiet.
            if wanted < CFRunLoopTimerGetNextFireDate(timer) {
                CFRunLoopTimerSetNextFireDate(timer, wanted);
                CFRunLoopWakeUp(CFRunLoopGetMain());
            }
        }
    }

    pub(super) fn slow_down_when_idle() {
        let timer = TIMER.load(Ordering::Acquire) as CFRunLoopTimerRef;
        if timer.is_null() {
            return;
        }
        // SAFETY: as in `schedule`.
        unsafe {
            let now_cf = CFAbsoluteTimeGetCurrent();
            let seen = last_work();
            // On screen, recent work keeps the full pace a while for what
            // follows it. Off screen nothing is drawn, and CEF asks for work
            // every few hundred milliseconds even when idle (BUG-061), which
            // would keep the pump at 60Hz all day; there each request is
            // served as it comes, through `REQUESTED` and `schedule`.
            let on_screen = app_on_screen();
            if on_screen && now_secs() - seen < IDLE_AFTER {
                return;
            }
            let requested = f64::from_bits(REQUESTED.load(Ordering::Acquire));
            let next = idle_fire_date(now_cf, idle_interval(on_screen), requested);
            if CFRunLoopTimerGetNextFireDate(timer) < next {
                CFRunLoopTimerSetNextFireDate(timer, next);
            }
            // Work asked for from another thread in the meantime must not wait
            // for the slow tick.
            if last_work() != seen {
                note_work(now_secs());
                CFRunLoopTimerSetNextFireDate(timer, now_cf);
            }
        }
    }

    extern "C" fn on_tick(_timer: CFRunLoopTimerRef, info: *mut c_void) {
        if info.is_null() {
            return;
        }
        let state = unsafe { &*(info as *const PumpState) };
        // SAFETY: CFAbsoluteTimeGetCurrent only reads the clock.
        served_requests(unsafe { CFAbsoluteTimeGetCurrent() });
        tick(state);
    }
}

/// Tracks the armed timer deadline for the Windows `SetTimer`-backed pump so
/// repeated `WM_APP_SCHEDULE` messages can only pull the next tick earlier and
/// never starve `WM_TIMER` by pushing its deadline forward.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
struct TimerDeadline {
    next_fire: Option<f64>,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl TimerDeadline {
    const fn new() -> Self {
        Self { next_fire: None }
    }

    fn delay_secs_to_ms(secs: f64) -> u32 {
        (secs * 1000.0).round().clamp(1.0, u32::MAX as f64) as u32
    }

    /// Records that the timer is armed to fire after `delay_secs` from `now`,
    /// returning the Win32 `SetTimer` interval in milliseconds.
    fn arm(&mut self, now: f64, delay_secs: f64) -> u32 {
        let delay_ms = Self::delay_secs_to_ms(delay_secs);
        self.next_fire = Some(now + f64::from(delay_ms) / 1000.0);
        delay_ms
    }

    /// Resets the deadline when `WM_TIMER` fires or a zero-delay tick runs.
    fn clear(&mut self) {
        self.next_fire = None;
    }

    fn is_armed(&self) -> bool {
        self.next_fire.is_some()
    }

    /// Decides whether a non-zero `WM_APP_SCHEDULE(delay_ms)` should call
    /// `SetTimer`. Only returns `Some(clamped_ms)` when no earlier deadline is
    /// already armed (`wanted < next_fire`), updating `next_fire` accordingly.
    fn schedule_nonzero(&mut self, now: f64, delay_ms: u32) -> Option<u32> {
        let clamped_ms = delay_ms.max(1);
        let wanted = now + f64::from(clamped_ms) / 1000.0;
        match self.next_fire {
            Some(current) if wanted >= current => None,
            _ => {
                self.next_fire = Some(wanted);
                Some(clamped_ms)
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod driver {
    use std::{
        cell::Cell,
        ffi::c_void,
        rc::Rc,
        sync::atomic::{AtomicBool, AtomicPtr, Ordering},
    };

    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, PostMessageW, RegisterClassExW, SetTimer,
            HWND_MESSAGE, WM_APP, WM_TIMER, WNDCLASSEXW,
        },
    };

    use super::{
        last_work, now_secs, run_tick, PumpState, TimerDeadline, IDLE_AFTER, IDLE_INTERVAL,
        INTERVAL,
    };

    const TIMER_ID: usize = 1;
    const WM_APP_SCHEDULE: u32 = WM_APP + 1;

    static PUMP_HWND: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static SCHEDULE_ZERO_PENDING: AtomicBool = AtomicBool::new(false);

    thread_local! {
        static DEADLINE: Cell<TimerDeadline> = const { Cell::new(TimerDeadline::new()) };
    }

    pub(super) struct Handle {
        _hwnd: HWND,
    }

    unsafe fn arm_timer(hwnd: HWND, delay_secs: f64) {
        let now = now_secs();
        let ms = DEADLINE.with(|slot| {
            let mut deadline = slot.get();
            let ms = deadline.arm(now, delay_secs);
            slot.set(deadline);
            ms
        });
        SetTimer(hwnd, TIMER_ID, ms, None);
    }

    pub(super) fn start(_state: &Rc<PumpState>) -> Handle {
        let class_name: Vec<u16> = "OrbitCefPumpWindow\0".encode_utf16().collect();
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(wnd_proc);
            wc.hInstance = hinstance;
            wc.lpszClassName = class_name.as_ptr();
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            );
            if !hwnd.is_null() {
                PUMP_HWND.store(hwnd, Ordering::Release);
                arm_timer(hwnd, INTERVAL);
            }
            Handle { _hwnd: hwnd }
        }
    }

    pub(super) fn schedule(delay: f64) {
        let hwnd = PUMP_HWND.load(Ordering::Acquire) as HWND;
        if hwnd.is_null() {
            return;
        }
        let delay_ms = (delay * 1000.0).round().clamp(0.0, u32::MAX as f64) as usize;
        if delay_ms == 0 && SCHEDULE_ZERO_PENDING.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe {
            if PostMessageW(hwnd, WM_APP_SCHEDULE, delay_ms, 0) == 0 && delay_ms == 0 {
                SCHEDULE_ZERO_PENDING.store(false, Ordering::Release);
            }
        }
    }

    pub(super) fn slow_down_when_idle() {
        let hwnd = PUMP_HWND.load(Ordering::Acquire) as HWND;
        if hwnd.is_null() {
            return;
        }
        if now_secs() - last_work() < IDLE_AFTER {
            return;
        }
        unsafe {
            arm_timer(hwnd, IDLE_INTERVAL);
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TIMER if wparam == TIMER_ID => {
                DEADLINE.with(|slot| {
                    let mut deadline = slot.get();
                    deadline.clear();
                    slot.set(deadline);
                });
                run_tick();
                if !DEADLINE.with(|slot| slot.get().is_armed()) {
                    arm_timer(hwnd, INTERVAL);
                }
                0
            }
            WM_APP_SCHEDULE => {
                if wparam == 0 {
                    SCHEDULE_ZERO_PENDING.store(false, Ordering::Release);
                    DEADLINE.with(|slot| {
                        let mut deadline = slot.get();
                        deadline.clear();
                        slot.set(deadline);
                    });
                    run_tick();
                    if !DEADLINE.with(|slot| slot.get().is_armed()) {
                        arm_timer(hwnd, INTERVAL);
                    }
                } else {
                    let now = now_secs();
                    let delay_ms = u32::try_from(wparam).unwrap_or(u32::MAX);
                    let set_ms = DEADLINE.with(|slot| {
                        let mut deadline = slot.get();
                        let res = deadline.schedule_nonzero(now, delay_ms);
                        slot.set(deadline);
                        res
                    });
                    if let Some(ms) = set_ms {
                        SetTimer(hwnd, TIMER_ID, ms, None);
                    }
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(target_os = "linux")]
mod driver {
    use std::{
        rc::Rc,
        sync::{
            atomic::{AtomicBool, Ordering},
            Condvar, Mutex, OnceLock,
        },
        task::{Poll, Waker},
        time::{Duration, Instant},
    };

    use gpui::ForegroundExecutor;

    use super::{last_work, now_secs, run_tick, PumpState, IDLE_AFTER, IDLE_INTERVAL, INTERVAL};

    struct TickSignal {
        pending: AtomicBool,
        waker: Mutex<Option<Waker>>,
    }

    impl TickSignal {
        const fn new() -> Self {
            Self {
                pending: AtomicBool::new(false),
                waker: Mutex::new(None),
            }
        }

        fn notify(&self) {
            self.pending.store(true, Ordering::Release);
            if let Some(waker) = self.waker.lock().unwrap_or_else(|e| e.into_inner()).take() {
                waker.wake();
            }
        }

        async fn wait(&self) {
            std::future::poll_fn(|cx| {
                if self.pending.swap(false, Ordering::AcqRel) {
                    Poll::Ready(())
                } else {
                    *self.waker.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(cx.waker().clone());
                    if self.pending.swap(false, Ordering::AcqRel) {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                }
            })
            .await
        }
    }

    static TICK_SIGNAL: TickSignal = TickSignal::new();
    static EXECUTOR_STARTED: AtomicBool = AtomicBool::new(false);
    static WAKEUP: OnceLock<(Mutex<Option<Instant>>, Condvar)> = OnceLock::new();

    pub(super) struct Handle;

    pub(super) fn set_executor(exec: ForegroundExecutor) {
        if EXECUTOR_STARTED.swap(true, Ordering::AcqRel) {
            return;
        }
        exec.spawn(async move {
            loop {
                TICK_SIGNAL.wait().await;
                run_tick();
            }
        })
        .detach();
    }

    pub(super) fn start(_state: &Rc<PumpState>) -> Handle {
        let pair = WAKEUP.get_or_init(|| (Mutex::new(None), Condvar::new()));
        let _ = std::thread::Builder::new()
            .name("cef-pump".into())
            .spawn(move || {
                let (lock, cvar) = pair;
                loop {
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    let fallback = if now_secs() - last_work() < IDLE_AFTER {
                        Duration::from_secs_f64(INTERVAL)
                    } else {
                        Duration::from_secs_f64(IDLE_INTERVAL)
                    };
                    let wait = match *guard {
                        Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                        None => fallback,
                    };
                    if !wait.is_zero() {
                        let (new_guard, _) = cvar
                            .wait_timeout(guard, wait)
                            .unwrap_or_else(|e| e.into_inner());
                        guard = new_guard;
                    }
                    let should_tick = match *guard {
                        Some(deadline) => Instant::now() >= deadline,
                        None => true,
                    };
                    if should_tick {
                        *guard = None;
                        drop(guard);
                        TICK_SIGNAL.notify();
                    }
                }
            });
        Handle
    }

    pub(super) fn schedule(delay: f64) {
        let Some((lock, cvar)) = WAKEUP.get() else {
            return;
        };
        let wanted = Instant::now() + Duration::from_secs_f64(delay);
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(guard.map_or(wanted, |cur| cur.min(wanted)));
        cvar.notify_one();
    }

    pub(super) fn slow_down_when_idle() {}
}

fn flush_pending_native(state: &PumpState) -> usize {
    let pending: Vec<View> = {
        let Ok(views) = state.views.try_borrow() else {
            return 0;
        };
        if !views
            .iter()
            .any(|view| view.shared.is_windowed() && view.shared.has_pending_native())
        {
            return 0;
        }
        views
            .iter()
            .filter(|view| view.shared.is_windowed() && view.shared.has_pending_native())
            .cloned()
            .collect()
    };
    let count = pending.len();
    for view in pending {
        crate::panics::guard("a page's native view", || view.shared.apply_native());
    }
    count
}

/// Re-entrancy guard for [`tick`]. The macOS `CFRunLoopTimer` runs in
/// `kCFRunLoopCommonModes`, so nested run loops (native menus, open/save
/// panels, drags, JS dialogs) can fire the timer again while an outer `tick()`
/// is still executing. Re-entering `cef::do_message_loop_work()`, `tick_view`,
/// or `finish_quit` corrupts state or double-borrows gpui's `App`.
struct TickGuard;

impl TickGuard {
    fn try_enter() -> Option<Self> {
        IN_TICK.with(|in_tick| {
            if in_tick.replace(true) {
                REENTRANCY_PENDING.with(|pending| pending.set(true));
                return None;
            }
            Some(Self)
        })
    }
}

impl Drop for TickGuard {
    fn drop(&mut self) {
        IN_TICK.with(|in_tick| in_tick.set(false));
        if REENTRANCY_PENDING.with(|pending| pending.replace(false)) {
            schedule(0.);
        }
    }
}

/// Dispatches queued runtime events only when a listener is installed.
/// Returns `true` if the listener ran.
fn drain_runtime_events() -> bool {
    let has_events = RUNTIME_EVENTS.with(|events| !events.borrow().is_empty());
    if !has_events {
        return false;
    }
    // Taken out of its slot while it runs: a panic must not leave the
    // slot borrowed for good. Only drain `RUNTIME_EVENTS` once a listener
    // is present so events posted before `Runtime::on_event` are preserved.
    struct RuntimeListenerGuard(Option<RuntimeListener>);
    impl Drop for RuntimeListenerGuard {
        fn drop(&mut self) {
            if let Some(listener) = self.0.take() {
                RUNTIME_LISTENER.with(|slot| {
                    slot.borrow_mut().get_or_insert(listener);
                });
            }
        }
    }

    let Some(listener) = RUNTIME_LISTENER.with(|slot| slot.borrow_mut().take()) else {
        return false;
    };
    let mut guard = RuntimeListenerGuard(Some(listener));
    let events = RUNTIME_EVENTS.with(|events| std::mem::take(&mut *events.borrow_mut()));
    if let Some(listener) = guard.0.as_mut() {
        for event in events {
            crate::panics::guard("a browser event", || listener(event));
        }
    }
    true
}

fn tick(state: &PumpState) {
    if quit_finished() {
        return;
    }
    // A tick refused here is inside another (a nested run loop: a native
    // menu, panel or drag). `try_enter` marks it pending and the outer tick's
    // guard reschedules when it returns. Rescheduling at 0 here instead would
    // fire again at once in every nested-loop pass, a spin for as long as the
    // menu stays open.
    let Some(_tick_guard) = TickGuard::try_enter() else {
        return;
    };

    let tick_start = std::time::Instant::now();

    let native_flush_start = std::time::Instant::now();
    let _ = flush_pending_native(state);
    let native_flush_ms = native_flush_start.elapsed().as_secs_f64() * 1000.0;

    // Driving CEF here, with gpui's App unborrowed, is the whole point. Calling
    // this while the App is borrowed lets gpui's paint re-enter from the run
    // loop Chromium spins, which panics with "RefCell already borrowed".
    log::trace!(target: "perf", "tick");
    let cef_start = std::time::Instant::now();
    cef::do_message_loop_work();
    let cef_work_ms = cef_start.elapsed().as_secs_f64() * 1000.0;

    let disposals_start = std::time::Instant::now();
    for view in DISPOSALS.with(|disposals| disposals.take()) {
        match view {
            Disposal::Wrapped(view) => view.dispose(),
            Disposal::Loose(view) => view.dispose(),
        }
    }
    let disposals_ms = disposals_start.elapsed().as_secs_f64() * 1000.0;

    if let Quit::Closing { since } = QUIT.with(|quit| quit.get()) {
        tick_quitting(state, since);
        return;
    }

    // Everything from here on runs application code, each event and each
    // page on its own: one that panics is dropped, and the rest go on. The
    // message loop work above is CEF's and stays outside, so CEF is never
    // left halfway through it.
    let runtime_events_start = std::time::Instant::now();
    if drain_runtime_events() {
        check_after_panics(None);
    }
    let runtime_events_ms = runtime_events_start.elapsed().as_secs_f64() * 1000.0;

    // Snapshot, because the updates below run application code that may add or
    // remove webviews.
    let views = match state.views.try_borrow() {
        Ok(views) => views.clone(),
        Err(_) => return,
    };
    let views_count = views.len();

    let views_start = std::time::Instant::now();
    let mut frames_wanted = false;
    for view in views {
        crate::panics::guard("a page's events", || tick_view(&view));
        check_after_panics(Some(&view.cx));
        // Off-screen pages draw only when the pump sends a begin-frame. Keep
        // the pump at 60Hz while an off-screen page is active; once quiescent,
        // let the pump slow down too.
        frames_wanted |= view.accelerated
            && !view.shared.is_windowed()
            && !view.shared.osr_hidden()
            && view.shared.osr_active();
    }
    let views_ms = native_flush_ms + views_start.elapsed().as_secs_f64() * 1000.0;

    if !frames_wanted {
        driver::slow_down_when_idle();
    }

    let total_ms = tick_start.elapsed().as_secs_f64() * 1000.0;
    if total_ms >= 16.0 {
        crate::perf::signpost_event(
            "pump_stall",
            &format!(
                "total={total_ms:.1}ms cef={cef_work_ms:.1}ms disposals={disposals_ms:.1}ms events={runtime_events_ms:.1}ms views={views_ms:.1}ms n={views_count}"
            ),
        );
        crate::perf::record_event(
            "pump_stall",
            serde_json::json!({
                "total_ms": total_ms,
                "cef_work_ms": cef_work_ms,
                "disposals_ms": disposals_ms,
                "runtime_events_ms": runtime_events_ms,
                "views_ms": views_ms,
                "views_count": views_count,
            }),
        );
        if total_ms >= 50.0 && crate::perf::stall_warnings_enabled() {
            log::warn!(
                target: "perf",
                "pump stall {total_ms:.1}ms (cef={cef_work_ms:.1}ms disposals={disposals_ms:.1}ms events={runtime_events_ms:.1}ms views={views_ms:.1}ms views={views_count})"
            );
        } else {
            log::debug!(
                target: "perf",
                "pump stall {total_ms:.1}ms (cef={cef_work_ms:.1}ms disposals={disposals_ms:.1}ms events={runtime_events_ms:.1}ms views={views_ms:.1}ms views={views_count})"
            );
        }
    }
}

/// Once a panic has been caught (see `crate::panics`), makes sure gpui came
/// through it, and ends the process if it did not: a browser whose windows
/// never redraw again, and that cannot be quit, is worse than one that
/// crashed and comes back on the next launch.
fn check_after_panics(cx: Option<&AsyncApp>) {
    if !crate::panics::take_caught() {
        return;
    }
    let app = APP.with(|slot| slot.borrow().clone());
    let Some(cx) = cx.cloned().or(app) else {
        log::error!("a panic was caught before the browser was up; ending");
        std::process::abort();
    };
    if gpui_still_runs(&cx) {
        log::warn!("gpui came through the panic; carrying on");
        return;
    }
    log::error!("gpui cannot go on after the panic; ending, as the panic would have");
    std::process::abort();
}

/// Whether gpui still runs what is put off for it. A panic through one of
/// gpui's updates leaves it counting that update as under way for good, and
/// then nothing put off is run again: not a redraw, not a deferred call, not
/// this one.
fn gpui_still_runs(cx: &AsyncApp) -> bool {
    let ran = Rc::new(Cell::new(false));
    let flag = ran.clone();
    let asked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cx.update(|cx| cx.defer(move |_| flag.set(true)));
    }));
    asked.is_ok() && ran.get()
}

/// Quitting: tells each browser to go, then waits for them to. What a page
/// has waiting is answered here, while CEF can still take it, and after the
/// close: a "Leave site?" turned down once a close is forced lets it through.
fn tick_quitting(state: &PumpState, since: f64) {
    if let Ok(views) = state.views.try_borrow() {
        for view in views.iter() {
            view.shared.close_for_quit();
            view.media.deny_all();
            view.page.cancel_all();
        }
    }
    let waited = now_secs() - since;
    if super::handlers::live_browsers() == 0 || waited > QUIT_TIMEOUT {
        if waited > QUIT_TIMEOUT {
            log::warn!("browsers did not close in time; shutting down regardless");
        }
        finish_quit();
    }
}

fn tick_view(view: &View) {
    view.shared.end_target_session();
    if view.shared.browser_id() != 0 {
        view.page.take_auth_asks(view.shared.browser_id());
        if view.page.passwords.take_events(view.shared.browser_id()) {
            view.shared.mark_dirty();
        }
    }
    view.shared.follow_webkit();
    if view.shared.is_windowed() {
        tick_windowed(view);
    } else {
        tick_off_screen(view);
    }

    let mut stale = view.shared.take_stale_cpu_frames();
    let messages = view.shared.take_messages();
    let events = view.shared.take_events();
    let dirty = view.shared.take_dirty();
    if stale.is_empty() && !dirty {
        return;
    }

    let mut cx = view.cx.clone();
    let updated = view.webview.update(&mut cx, |_, cx| {
        // Release the textures the CPU path is done with.
        for frame in std::mem::take(&mut stale) {
            cx.drop_image(frame, None);
        }
        for message in messages {
            cx.emit(crate::WebviewEvent::Message(message));
        }
        for event in events {
            cx.emit(event);
        }
        if dirty {
            cx.notify();
        }
    });
    if updated.is_err() && !stale.is_empty() {
        view.cx.update(|cx| {
            for frame in stale {
                cx.drop_image(frame, None);
            }
        });
    }
}

/// Windowed mode: CEF draws, resizes and takes input by itself. What is left is
/// applying view changes gpui asked for, and passing shortcuts and focus the
/// page's view received back to gpui.
fn tick_windowed(view: &View) {
    view.shared.check_occlusion_recovery();
    view.shared.apply_native();

    let shortcuts = view.shared.take_shortcuts();
    let page_got_focus = view.shared.take_page_got_focus();
    if shortcuts.is_empty() && !page_got_focus {
        return;
    }
    let webview = view.webview.clone();
    let mut cx = view.cx.clone();
    // The window the page is laid out in now, which a page moved into
    // another window (a call popped out) no longer shares with its creator.
    let target = view.shared.window().unwrap_or(view.window);
    let result = cx.update_window(target, |_, window, cx| {
        if page_got_focus {
            if let Some(webview) = webview.upgrade() {
                let focus = webview.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
            }
        }
        for keystroke in shortcuts {
            window.dispatch_keystroke(keystroke, cx);
        }
    });
    if let Err(error) = result {
        log::warn!("could not hand a page event to gpui: {error}");
    }
}

/// Off-screen mode: resizes, capture refreshes and begin-frames.
fn tick_off_screen(view: &View) {
    let resized = view.shared.take_resize_to_send();
    if resized {
        if let Some(host) = view.shared.host() {
            use cef::ImplBrowserHost as _;
            log::trace!(target: "perf", "was_resized");
            host.was_resized();
        }
    }

    let input_waiting = view.shared.agent_input_waiting();
    if view.shared.osr_hidden() && !input_waiting {
        return;
    }

    // See `Shared::take_capture_refresh`: without this, a resize can leave CEF
    // waiting forever for a frame its capturer never produces.
    if view.shared.take_capture_refresh() {
        if let Some(host) = view.shared.host() {
            use cef::ImplBrowserHost as _;
            log::trace!(target: "perf", "invalidate");
            host.invalidate(cef::PaintElementType::VIEW);
        }
    }

    // With external_begin_frame_enabled, this is what makes CEF draw a frame.
    // The pump can tick more often than 60Hz (whenever CEF has work), so
    // frames are paced to the regular interval, except that a resize or an
    // agent's input waiting on the page has them come at the catch-up pace:
    // Chromium holds pointer moves for the next frame.
    if input_waiting {
        view.shared.note_activity();
    }
    let catching_up = view.accelerated && (view.shared.resize_in_flight() || input_waiting);
    let pace = if catching_up {
        CATCH_UP_INTERVAL
    } else if view.shared.osr_active() {
        INTERVAL
    } else {
        OSR_IDLE_INTERVAL
    };
    if view.accelerated && (resized || view.shared.begin_frame_due(pace)) {
        if let Some(host) = view.shared.host() {
            use cef::ImplBrowserHost as _;
            host.send_external_begin_frame();
        }
    }
    if catching_up {
        schedule(CATCH_UP_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_tick_slows_to_a_second_only_off_screen() {
        assert_eq!(idle_interval(true), IDLE_INTERVAL);
        assert_eq!(idle_interval(false), BACKGROUND_IDLE_INTERVAL);
    }

    #[test]
    fn slow_idle_tick_still_comes_when_a_request_is_due() {
        // A request 200ms out is kept even though the tick would wait 1s.
        assert_eq!(idle_fire_date(100., 1., 100.2), 100.2);
        // The on-screen tick is sooner than that request, so it wins.
        assert_eq!(
            idle_fire_date(100., IDLE_INTERVAL, 100.2),
            100. + IDLE_INTERVAL
        );
        // A request for right away made during this tick runs the next now.
        assert_eq!(idle_fire_date(100., 1., 99.99), 100.);
        // No request: the full idle wait.
        assert_eq!(idle_fire_date(100., 1., f64::INFINITY), 101.);
    }

    #[test]
    fn requests_may_ask_as_far_out_as_the_slowest_idle_tick() {
        let expected = if cfg!(target_os = "macos") {
            BACKGROUND_IDLE_INTERVAL
        } else {
            IDLE_INTERVAL
        };
        assert_eq!(MAX_REQUEST_DELAY, expected);
    }

    #[test]
    fn tick_guard_blocks_reentrancy_and_clears_on_drop() {
        assert!(!IN_TICK.with(Cell::get));
        assert!(!REENTRANCY_PENDING.with(Cell::get));

        let outer = TickGuard::try_enter().expect("outer tick should enter");
        assert!(IN_TICK.with(Cell::get));
        assert!(!REENTRANCY_PENDING.with(Cell::get));

        // Nested entry is refused and marks re-entrancy pending.
        assert!(TickGuard::try_enter().is_none());
        assert!(IN_TICK.with(Cell::get));
        assert!(REENTRANCY_PENDING.with(Cell::get));

        // Dropping the outer guard resets both flags and allows subsequent ticks.
        drop(outer);
        assert!(!IN_TICK.with(Cell::get));
        assert!(!REENTRANCY_PENDING.with(Cell::get));

        let next = TickGuard::try_enter().expect("subsequent tick should enter");
        assert!(IN_TICK.with(Cell::get));
        drop(next);
        assert!(!IN_TICK.with(Cell::get));
    }

    #[test]
    fn tick_guard_resets_after_unwind() {
        let result = std::panic::catch_unwind(|| {
            let _outer = TickGuard::try_enter().expect("outer tick should enter");
            assert!(TickGuard::try_enter().is_none());
            panic!("simulated tick panic");
        });
        assert!(result.is_err());
        assert!(!IN_TICK.with(Cell::get));
        assert!(!REENTRANCY_PENDING.with(Cell::get));
        assert!(TickGuard::try_enter().is_some());
    }

    #[test]
    fn runtime_events_wait_until_listener_is_installed() {
        RUNTIME_LISTENER.with(|slot| *slot.borrow_mut() = None);
        RUNTIME_EVENTS.with(|events| events.borrow_mut().clear());

        post(crate::RuntimeEvent::Relaunched(vec![
            "https://example.com".to_string()
        ]));
        // Without a listener installed, draining must not discard queued events.
        assert!(!drain_runtime_events());
        assert_eq!(RUNTIME_EVENTS.with(|events| events.borrow().len()), 1);

        let seen = Rc::new(RefCell::new(Vec::new()));
        let seen_clone = Rc::clone(&seen);
        set_runtime_listener(Box::new(move |event| {
            if let crate::RuntimeEvent::Relaunched(args) = event {
                seen_clone.borrow_mut().extend(args);
            }
        }));

        assert!(drain_runtime_events());
        assert_eq!(*seen.borrow(), vec!["https://example.com".to_string()]);
        assert!(RUNTIME_EVENTS.with(|events| events.borrow().is_empty()));

        // Clean up thread-local listener.
        RUNTIME_LISTENER.with(|slot| *slot.borrow_mut() = None);
    }

    #[test]
    fn timer_deadline_pulls_earlier_and_never_starves_on_later_schedules() {
        let assert_deadline = |actual: Option<f64>, expected: f64| {
            let actual = actual.expect("expected armed deadline");
            assert!(
                (actual - expected).abs() < 1e-9,
                "expected deadline ~{expected}, got {actual}"
            );
        };

        let mut deadline = TimerDeadline::new();
        assert!(!deadline.is_armed());

        // Initial arm at 60Hz (~17ms).
        let ms = deadline.arm(1.000, INTERVAL);
        assert_eq!(ms, 17);
        assert!(deadline.is_armed());
        assert_deadline(deadline.next_fire, 1.017);

        // Repeated 16ms schedules every 5ms must NOT push the 1.017 deadline out.
        assert_eq!(deadline.schedule_nonzero(1.005, 16), None);
        assert_eq!(deadline.schedule_nonzero(1.010, 16), None);
        assert_eq!(deadline.schedule_nonzero(1.015, 16), None);
        assert_deadline(deadline.next_fire, 1.017);

        // Even an overdue timer must not be postponed by a later schedule.
        assert_eq!(deadline.schedule_nonzero(1.050, 16), None);
        assert_deadline(deadline.next_fire, 1.017);

        // Clearing on WM_TIMER / zero-delay tick allows arming a fresh deadline.
        deadline.clear();
        assert!(!deadline.is_armed());
        assert_eq!(deadline.arm(2.000, IDLE_INTERVAL), 33);
        assert_deadline(deadline.next_fire, 2.033);

        // A shorter delay pulls the fire deadline earlier.
        assert_eq!(deadline.schedule_nonzero(2.005, 8), Some(8));
        assert_deadline(deadline.next_fire, 2.013);

        // An equal or later delay after pulling earlier is ignored.
        assert_eq!(deadline.schedule_nonzero(2.005, 8), None);
        assert_eq!(deadline.schedule_nonzero(2.008, 8), None);
        assert_deadline(deadline.next_fire, 2.013);
    }
}
