//! Lightweight performance instrumentation: JSONL event logging, macOS
//! `os_signpost` intervals/events, and pure frame-pacing hitch tracking.

use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

static JSONL_WRITER: OnceLock<Mutex<JsonlSink>> = OnceLock::new();
static START_INSTANT: OnceLock<Instant> = OnceLock::new();
static STALL_WARNINGS_ENABLED: AtomicBool = AtomicBool::new(true);

struct JsonlSink {
    path: PathBuf,
    writer: Option<BufWriter<File>>,
}

impl JsonlSink {
    fn open(&mut self) -> std::io::Result<&mut BufWriter<File>> {
        if self.writer.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.writer = Some(BufWriter::new(file));
        }
        Ok(self.writer.as_mut().expect("writer just opened"))
    }
}

/// Enables append-only JSONL performance event logging at `path`, creating
/// parent directories if needed. The file handle itself is opened lazily on
/// the first event so CEF startup cannot close an early file descriptor.
pub fn enable_jsonl_log(path: PathBuf) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let _ = OpenOptions::new().create(true).append(true).open(&path)?;
    let _ = START_INSTANT.get_or_init(Instant::now);
    let _ = JSONL_WRITER.set(Mutex::new(JsonlSink {
        path: path.clone(),
        writer: None,
    }));
    log::debug!(target: "perf", "jsonl log enabled at {}", path.display());
    Ok(())
}

/// Returns whether JSONL performance logging has been enabled.
pub fn jsonl_enabled() -> bool {
    JSONL_WRITER.get().is_some()
}

/// Controls whether pump stalls >= 50ms emit `log::warn!` (otherwise
/// `log::debug!`).
pub fn set_stall_warnings_enabled(enabled: bool) {
    STALL_WARNINGS_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Returns whether pump stalls >= 50ms emit `log::warn!`.
pub fn stall_warnings_enabled() -> bool {
    STALL_WARNINGS_ENABLED.load(Ordering::Relaxed)
}

/// Records a structured JSONL event if JSONL logging is enabled, injecting
/// `"ts_ms"` and `"kind"`. Fast-returns when disabled.
pub fn record_event(kind: &'static str, mut payload: serde_json::Value) {
    let Some(writer) = JSONL_WRITER.get() else {
        return;
    };
    let ts_ms = START_INSTANT
        .get_or_init(Instant::now)
        .elapsed()
        .as_secs_f64()
        * 1000.0;
    let record = match payload.as_object_mut() {
        Some(map) => {
            map.insert("ts_ms".to_string(), serde_json::json!(ts_ms));
            map.insert("kind".to_string(), serde_json::json!(kind));
            payload
        }
        None => serde_json::json!({
            "ts_ms": ts_ms,
            "kind": kind,
            "payload": payload,
        }),
    };
    let mut guard = writer.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(out) = guard.open() else {
        return;
    };
    if let Err(err) = serde_json::to_writer(&mut *out, &record) {
        log::warn!(target: "perf", "jsonl serialize failed for {kind}: {err}");
        return;
    }
    if let Err(err) = out.write_all(b"\n").and_then(|()| out.flush()) {
        log::warn!(target: "perf", "jsonl write/flush failed for {kind}: {err}");
        guard.writer = None;
    }
}

#[cfg(target_os = "macos")]
mod signpost_ffi {
    use std::ffi::{c_char, CString};

    extern "C" {
        fn orbit_signpost_enabled() -> bool;
        fn orbit_signpost_id() -> u64;
        fn orbit_signpost_begin(id: u64, name: *const c_char);
        fn orbit_signpost_end(id: u64, name: *const c_char, detail: *const c_char);
        fn orbit_signpost_event(name: *const c_char, detail: *const c_char);
    }

    fn to_cstring(s: &str) -> CString {
        CString::new(s).unwrap_or_else(|_| {
            let sanitized: String = s.chars().map(|c| if c == '\0' { ' ' } else { c }).collect();
            CString::new(sanitized).unwrap_or_default()
        })
    }

    pub(super) fn id() -> u64 {
        unsafe { orbit_signpost_id() }
    }

    pub(super) fn begin(id: u64, name: &str) {
        if unsafe { !orbit_signpost_enabled() } {
            return;
        }
        let c_name = to_cstring(name);
        unsafe { orbit_signpost_begin(id, c_name.as_ptr()) };
    }

    pub(super) fn end(id: u64, name: &str, detail: &str) {
        if unsafe { !orbit_signpost_enabled() } {
            return;
        }
        let c_name = to_cstring(name);
        let c_detail = to_cstring(detail);
        unsafe { orbit_signpost_end(id, c_name.as_ptr(), c_detail.as_ptr()) };
    }

    pub(super) fn event(name: &str, detail: &str) {
        if unsafe { !orbit_signpost_enabled() } {
            return;
        }
        let c_name = to_cstring(name);
        let c_detail = to_cstring(detail);
        unsafe { orbit_signpost_event(c_name.as_ptr(), c_detail.as_ptr()) };
    }
}

#[cfg(not(target_os = "macos"))]
mod signpost_ffi {
    pub(super) fn id() -> u64 {
        0
    }

    pub(super) fn begin(_id: u64, _name: &str) {}

    pub(super) fn end(_id: u64, _name: &str, _detail: &str) {}

    pub(super) fn event(_name: &str, _detail: &str) {}
}

/// Generates a unique `os_signpost` interval ID (0 when signposts are disabled).
pub fn signpost_id() -> u64 {
    signpost_ffi::id()
}

/// Begins an `os_signpost` interval with the given ID and name.
pub fn signpost_begin(id: u64, name: &str) {
    signpost_ffi::begin(id, name);
}

/// Ends an `os_signpost` interval with the given ID, name, and detail string.
pub fn signpost_end(id: u64, name: &str, detail: &str) {
    signpost_ffi::end(id, name, detail);
}

/// Emits a point-in-time `os_signpost` event.
pub fn signpost_event(name: &str, detail: &str) {
    signpost_ffi::event(name, detail);
}

/// RAII guard for an `os_signpost` interval that measures elapsed wall time and
/// closes the interval on [`SignpostSpan::finish`] or [`Drop`].
pub struct SignpostSpan {
    id: u64,
    name: &'static str,
    start: Instant,
    finished: bool,
}

impl SignpostSpan {
    /// Starts a new signpost interval named `name`.
    pub fn begin(name: &'static str) -> Self {
        let id = signpost_id();
        signpost_begin(id, name);
        Self {
            id,
            name,
            start: Instant::now(),
            finished: false,
        }
    }

    /// Finishes the signpost interval with `detail` and returns its elapsed
    /// duration.
    pub fn finish(mut self, detail: &str) -> Duration {
        self.finished = true;
        signpost_end(self.id, self.name, detail);
        self.start.elapsed()
    }
}

impl Drop for SignpostSpan {
    fn drop(&mut self) {
        if !self.finished {
            signpost_end(self.id, self.name, "dropped");
        }
    }
}

/// Summary of frame-pacing cadence and hitches over a tracked window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FramePacingSummary {
    pub duration_ms: f64,
    pub frame_count: u32,
    pub max_frame_gap_ms: f64,
    pub hitch_16ms: u32,
    pub hitch_8ms: u32,
    pub total_hitch_16ms: f64,
}

const FRAME_BUDGET_60HZ_MS: f64 = 1000.0 / 60.0;
const HITCH_16MS_THRESHOLD_MS: f64 = 20.0;
const HITCH_8MS_THRESHOLD_MS: f64 = 12.0;

/// Tracks frame timestamps to detect 8ms (120Hz) and 16ms (60Hz) pacing
/// hitches without allocating.
#[derive(Clone)]
pub struct FramePacingTracker {
    start: Instant,
    last_frame: Option<Instant>,
    frame_count: u32,
    max_frame_gap_ms: f64,
    hitch_16ms: u32,
    hitch_8ms: u32,
    total_hitch_16ms: f64,
}

impl FramePacingTracker {
    /// Creates a new tracker anchored at `start`.
    pub fn new(start: Instant) -> Self {
        Self {
            start,
            last_frame: None,
            frame_count: 0,
            max_frame_gap_ms: 0.0,
            hitch_16ms: 0,
            hitch_8ms: 0,
            total_hitch_16ms: 0.0,
        }
    }

    /// Records a frame arrival at `now` and updates gap and hitch counters.
    pub fn on_frame(&mut self, now: Instant) {
        self.record_gap(now);
        self.last_frame = Some(now);
        self.frame_count += 1;
    }

    fn record_gap(&mut self, now: Instant) {
        let prev = self.last_frame.unwrap_or(self.start);
        let gap_ms = now.saturating_duration_since(prev).as_secs_f64() * 1000.0;
        if gap_ms > self.max_frame_gap_ms {
            self.max_frame_gap_ms = gap_ms;
        }
        if gap_ms > HITCH_8MS_THRESHOLD_MS {
            self.hitch_8ms += 1;
        }
        if gap_ms > HITCH_16MS_THRESHOLD_MS {
            self.hitch_16ms += 1;
            self.total_hitch_16ms += gap_ms - FRAME_BUDGET_60HZ_MS;
        }
    }

    /// Returns the accumulated frame-pacing summary up to `end`.
    pub fn summary(&self, end: Instant) -> FramePacingSummary {
        // The render that ends a switch is outside the animation loop. Count
        // that interval without inventing a callback or mutating the tracker.
        let mut total = self.clone();
        total.record_gap(end);
        FramePacingSummary {
            duration_ms: end.saturating_duration_since(self.start).as_secs_f64() * 1000.0,
            frame_count: self.frame_count,
            max_frame_gap_ms: total.max_frame_gap_ms,
            hitch_16ms: total.hitch_16ms,
            hitch_8ms: total.hitch_8ms,
            total_hitch_16ms: total.total_hitch_16ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempFileGuard(PathBuf);

    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn frame_pacing_zero_frames() {
        let t0 = Instant::now();
        let tracker = FramePacingTracker::new(t0);
        let summary = tracker.summary(t0 + Duration::from_millis(100));
        assert_eq!(summary.frame_count, 0);
        assert_eq!(summary.max_frame_gap_ms, 100.0);
        assert_eq!(summary.hitch_16ms, 1);
        assert_eq!(summary.hitch_8ms, 1);
        assert!(summary.total_hitch_16ms > 83.);
        assert!((summary.duration_ms - 100.0).abs() < 1e-6);
    }

    #[test]
    fn tail_gap_counts_once_without_a_synthetic_frame() {
        let start = Instant::now();
        let mut tracker = FramePacingTracker::new(start);
        tracker.on_frame(start + Duration::from_millis(10));
        for _ in 0..2 {
            let result = tracker.summary(start + Duration::from_millis(55));
            assert_eq!(result.max_frame_gap_ms, 45.);
            assert_eq!(result.frame_count, 1);
            assert_eq!(result.hitch_16ms, 1);
        }
    }

    #[test]
    fn frame_pacing_smooth_60fps_and_120fps() {
        let t0 = Instant::now();

        let mut tracker_60 = FramePacingTracker::new(t0);
        for i in 0..10 {
            tracker_60.on_frame(t0 + Duration::from_micros(i * 16_667));
        }
        let s60 = tracker_60.summary(t0 + Duration::from_micros(10 * 16_667));
        assert_eq!(s60.frame_count, 10);
        assert_eq!(s60.hitch_16ms, 0);
        assert_eq!(s60.total_hitch_16ms, 0.0);

        let mut tracker_120 = FramePacingTracker::new(t0);
        for i in 0..10 {
            tracker_120.on_frame(t0 + Duration::from_micros(i * 8_333));
        }
        let s120 = tracker_120.summary(t0 + Duration::from_micros(10 * 8_333));
        assert_eq!(s120.frame_count, 10);
        assert_eq!(s120.hitch_8ms, 0);
        assert_eq!(s120.hitch_16ms, 0);
        assert_eq!(s120.total_hitch_16ms, 0.0);
    }

    #[test]
    fn frame_pacing_single_35ms_hitch_and_multi_hitch() {
        let t0 = Instant::now();
        let mut tracker = FramePacingTracker::new(t0);
        tracker.on_frame(t0);
        tracker.on_frame(t0 + Duration::from_millis(16));
        tracker.on_frame(t0 + Duration::from_millis(51)); // 35ms gap
        let s1 = tracker.summary(t0 + Duration::from_millis(51));
        assert_eq!(s1.frame_count, 3);
        assert_eq!(s1.hitch_16ms, 1);
        assert!((s1.max_frame_gap_ms - 35.0).abs() < 1e-6);
        assert!(s1.total_hitch_16ms > 18.0);

        tracker.on_frame(t0 + Duration::from_millis(75)); // 24ms gap
        let s2 = tracker.summary(t0 + Duration::from_millis(75));
        assert_eq!(s2.frame_count, 4);
        assert_eq!(s2.hitch_16ms, 2);
        assert_eq!(s2.hitch_8ms, 3);
        assert!((s2.max_frame_gap_ms - 35.0).abs() < 1e-6);
    }

    #[test]
    fn frame_pacing_tolerates_display_link_jitter_and_catches_real_hitches() {
        let t0 = Instant::now();

        // 17.6ms frames (typical CVDisplayLink jitter on 60Hz) must not count as 16ms hitches.
        let mut tracker_60 = FramePacingTracker::new(t0);
        for i in 1..=5 {
            tracker_60.on_frame(t0 + Duration::from_micros(i * 17_600));
        }
        let s60_jitter = tracker_60.summary(t0 + Duration::from_micros(5 * 17_600));
        assert_eq!(s60_jitter.hitch_16ms, 0);
        assert_eq!(s60_jitter.total_hitch_16ms, 0.0);

        // A 22.0ms frame must count as a real 16ms hitch.
        tracker_60.on_frame(t0 + Duration::from_micros(5 * 17_600) + Duration::from_millis(22));
        let s60_hitch =
            tracker_60.summary(t0 + Duration::from_micros(5 * 17_600) + Duration::from_millis(22));
        assert_eq!(s60_hitch.hitch_16ms, 1);
        assert!(s60_hitch.total_hitch_16ms > 5.0);

        // 120Hz: 10.5ms frames stay under the 12ms threshold, while 13.0ms counts as an 8ms hitch.
        let mut tracker_120 = FramePacingTracker::new(t0);
        for i in 1..=4 {
            tracker_120.on_frame(t0 + Duration::from_micros(i * 10_500));
        }
        let s120_jitter = tracker_120.summary(t0 + Duration::from_micros(4 * 10_500));
        assert_eq!(s120_jitter.hitch_8ms, 0);
        assert_eq!(s120_jitter.hitch_16ms, 0);

        tracker_120.on_frame(t0 + Duration::from_micros(4 * 10_500) + Duration::from_millis(13));
        let s120_hitch =
            tracker_120.summary(t0 + Duration::from_micros(4 * 10_500) + Duration::from_millis(13));
        assert_eq!(s120_hitch.hitch_8ms, 1);
        assert_eq!(s120_hitch.hitch_16ms, 0);
    }

    #[test]
    fn record_event_noop_when_disabled_and_writes_jsonl_when_enabled() {
        assert!(!jsonl_enabled());
        // Must be a fast no-op when disabled.
        record_event("disabled_event", serde_json::json!({"ok": false}));

        let path = std::env::temp_dir().join(format!(
            "gpui-cef-perf-test-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _guard = TempFileGuard(path.clone());

        enable_jsonl_log(path.clone()).expect("enable_jsonl_log should succeed");
        assert!(jsonl_enabled());

        record_event("test_event", serde_json::json!({"value": 42}));

        let contents = std::fs::read_to_string(&path).expect("jsonl file should exist");
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 1);
        let parsed: serde_json::Value =
            serde_json::from_str(lines[0]).expect("line should be valid json");
        assert_eq!(parsed["kind"], "test_event");
        assert_eq!(parsed["value"], 42);
        assert!(parsed["ts_ms"].as_f64().is_some());
    }

    #[test]
    fn signpost_span_smoke() {
        let span = SignpostSpan::begin("smoke_test");
        let elapsed = span.finish("ok");
        assert!(elapsed < Duration::from_secs(5));

        // Also exercise Drop fallback when finish() is not called.
        let _dropped = SignpostSpan::begin("smoke_drop");
    }
}
