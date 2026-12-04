//! macOS system memory pressure listener (`DISPATCH_SOURCE_TYPE_MEMORYPRESSURE`).
//!
//! Listens to GCD memory-pressure events on a background queue, rate-limits
//! bursts, and forwards `Level::Warning` / `Level::Critical` onto GPUI's main
//! thread to freeze or discard background tabs across every open window.

use std::time::{Duration, Instant};

use gpui::App;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Warning,
    Critical,
}

#[cfg(any(target_os = "macos", test))]
const DISPATCH_MEMORYPRESSURE_WARN: usize = 0x2;
#[cfg(any(target_os = "macos", test))]
const DISPATCH_MEMORYPRESSURE_CRITICAL: usize = 0x4;

#[cfg(any(target_os = "macos", test))]
const WARNING_COOLDOWN: Duration = Duration::from_secs(15);
#[cfg(any(target_os = "macos", test))]
const CRITICAL_COOLDOWN: Duration = Duration::from_secs(2);

impl Level {
    /// Maps a `DISPATCH_MEMORYPRESSURE_*` bitmask from `dispatch_source_get_data`
    /// to a pressure level, preferring `Critical` when both bits are set.
    #[cfg(any(target_os = "macos", test))]
    pub fn from_dispatch_flags(mask: usize) -> Option<Self> {
        if (mask & DISPATCH_MEMORYPRESSURE_CRITICAL) != 0 {
            Some(Self::Critical)
        } else if (mask & DISPATCH_MEMORYPRESSURE_WARN) != 0 {
            Some(Self::Warning)
        } else {
            None
        }
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct RateLimiter {
    last_warning: Option<Instant>,
    last_critical: Option<Instant>,
}

#[cfg(any(target_os = "macos", test))]
impl RateLimiter {
    /// Returns `true` if `level` should be forwarded at `now`.
    /// Duplicate `Warning` bursts within 15s are ignored; `Critical` is never
    /// debounced longer than 2s.
    fn should_dispatch(&mut self, level: Level, now: Instant) -> bool {
        match level {
            Level::Warning => {
                if self
                    .last_warning
                    .is_some_and(|prev| now.saturating_duration_since(prev) < WARNING_COOLDOWN)
                {
                    return false;
                }
                self.last_warning = Some(now);
                true
            }
            Level::Critical => {
                if self
                    .last_critical
                    .is_some_and(|prev| now.saturating_duration_since(prev) < CRITICAL_COOLDOWN)
                {
                    return false;
                }
                self.last_critical = Some(now);
                true
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{ffi::c_void, ptr, sync::Mutex, time::Instant};

    use futures::{channel::mpsc, StreamExt as _};
    use gpui::App;

    use super::{Level, RateLimiter};
    use crate::browser::BrowserWindow;

    const DISPATCH_QUEUE_PRIORITY_DEFAULT: isize = 0;
    const DISPATCH_MEMORYPRESSURE_MASK: usize =
        super::DISPATCH_MEMORYPRESSURE_WARN | super::DISPATCH_MEMORYPRESSURE_CRITICAL;

    unsafe extern "C" {
        static _dispatch_source_type_memorypressure: c_void;
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
        fn dispatch_source_create(
            source_type: *const c_void,
            handle: usize,
            mask: usize,
            queue: *mut c_void,
        ) -> *mut c_void;
        fn dispatch_source_set_event_handler_f(
            source: *mut c_void,
            handler: extern "C" fn(*mut c_void),
        );
        fn dispatch_source_get_data(source: *mut c_void) -> usize;
        fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
        fn dispatch_resume(object: *mut c_void);
    }

    struct SourceContext {
        source: *mut c_void,
        tx: mpsc::UnboundedSender<Level>,
        limiter: Mutex<RateLimiter>,
    }

    // `source` is only read via `dispatch_source_get_data` from GCD's handler.
    unsafe impl Send for SourceContext {}
    unsafe impl Sync for SourceContext {}

    extern "C" fn on_memory_pressure_event(raw_ctx: *mut c_void) {
        if raw_ctx.is_null() {
            return;
        }
        let ctx = unsafe { &*(raw_ctx as *const SourceContext) };
        let flags = unsafe { dispatch_source_get_data(ctx.source) };
        let Some(level) = Level::from_dispatch_flags(flags) else {
            return;
        };
        let allow = ctx
            .limiter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .should_dispatch(level, Instant::now());
        if allow {
            let _ = ctx.tx.unbounded_send(level);
        }
    }

    pub fn start(cx: &mut App) {
        let (tx, mut rx) = mpsc::unbounded();

        unsafe {
            let queue = dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT, 0);
            let source = dispatch_source_create(
                ptr::addr_of!(_dispatch_source_type_memorypressure),
                0,
                DISPATCH_MEMORYPRESSURE_MASK,
                queue,
            );
            if source.is_null() {
                log::warn!("failed to create GCD memory pressure dispatch source");
                return;
            }
            let ctx = Box::into_raw(Box::new(SourceContext {
                source,
                tx,
                limiter: Mutex::new(RateLimiter::default()),
            }));
            dispatch_set_context(source, ctx.cast());
            dispatch_source_set_event_handler_f(source, on_memory_pressure_event);
            dispatch_resume(source);
        }

        cx.spawn(async move |cx| {
            while let Some(level) = rx.next().await {
                match level {
                    Level::Warning | Level::Critical => {
                        gpui_cef::OsrFrameHandle::clear_cache();
                    }
                }
                cx.update(|cx| {
                    let windows: Vec<_> = cx
                        .windows()
                        .into_iter()
                        .filter_map(|w| w.downcast::<BrowserWindow>())
                        .collect();
                    for window in windows {
                        let _ = window.update(cx, |browser, _, cx| {
                            browser.on_memory_pressure(level, cx);
                        });
                    }
                });
            }
        })
        .detach();
    }
}

#[cfg(target_os = "macos")]
pub fn start(cx: &mut App) {
    macos::start(cx);
}

#[cfg(not(target_os = "macos"))]
pub fn start(_cx: &mut App) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_flags_map_to_pressure_levels() {
        assert_eq!(Level::from_dispatch_flags(0), None);
        assert_eq!(Level::from_dispatch_flags(0x1), None);
        assert_eq!(
            Level::from_dispatch_flags(DISPATCH_MEMORYPRESSURE_WARN),
            Some(Level::Warning)
        );
        assert_eq!(
            Level::from_dispatch_flags(DISPATCH_MEMORYPRESSURE_CRITICAL),
            Some(Level::Critical)
        );
        // Critical takes precedence if both bits are set.
        assert_eq!(
            Level::from_dispatch_flags(
                DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL
            ),
            Some(Level::Critical)
        );
    }

    #[test]
    fn rate_limiter_debounces_warning_for_15s_and_critical_for_2s() {
        let mut limiter = RateLimiter::default();
        let t0 = Instant::now();

        assert!(limiter.should_dispatch(Level::Warning, t0));
        assert!(!limiter.should_dispatch(Level::Warning, t0 + Duration::from_secs(14)));
        assert!(limiter.should_dispatch(Level::Warning, t0 + Duration::from_secs(15)));

        // Critical is never blocked by Warning and has at most a 2s cooldown.
        assert!(limiter.should_dispatch(Level::Critical, t0 + Duration::from_secs(1)));
        assert!(!limiter.should_dispatch(Level::Critical, t0 + Duration::from_secs(2)));
        assert!(limiter.should_dispatch(Level::Critical, t0 + Duration::from_secs(3)));
    }
}
