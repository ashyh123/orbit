//! Native `adblock-rust` network request filtering for CEF's IO thread.

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, OnceLock,
    },
};

use adblock::{lists::ParseOptions, request::Request, Engine, FilterSet};
use cef::ResourceType;

const BUNDLED_RULES: &str = include_str!("../../../assets/adblock_rules.txt");

// Compile-time guarantee that `Engine` and `AdblockControl` can be shared
// across the GPUI main thread and CEF's IO thread without locking.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Engine>();
    assert_send_sync::<AdblockControl>();
};

/// Per-webview adblock toggle and blocked-request counter.
///
/// Stored directly on `GpuiCefRequestHandler` / `GpuiCefResourceRequestHandler`
/// so CEF's IO thread can read and update it via atomics without ever touching
/// `Rc<PageState>` or `Shared`'s `Cell`/`RefCell` fields.
#[derive(Debug)]
pub struct AdblockControl {
    enabled: AtomicBool,
    blocked_count: AtomicU64,
}

impl AdblockControl {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            blocked_count: AtomicU64::new(0),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn blocked_count(&self) -> u64 {
        self.blocked_count.load(Ordering::Relaxed)
    }

    pub fn increment_blocked(&self) {
        self.blocked_count.fetch_add(1, Ordering::Relaxed);
    }
}

static CUSTOM_RULES_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Registers an optional local filter-list file (e.g. `<profile>/adblock-rules.txt`)
/// to merge with the bundled ruleset when the global adblock engine initializes.
pub fn set_adblock_custom_rules_path(path: PathBuf) {
    let _ = CUSTOM_RULES_PATH.set(path);
}

fn build_filter_set(bundled: &str, custom: Option<&str>) -> FilterSet {
    let mut set = FilterSet::new(false);
    set.add_filter_list(bundled.to_string(), ParseOptions::default());
    if let Some(extra) = custom {
        if !extra.trim().is_empty() {
            set.add_filter_list(extra.to_string(), ParseOptions::default());
        }
    }
    set
}

/// Shared, immutable adblock engine initialized once from the bundled ruleset
/// plus any optional offline custom rules file.
fn global_engine() -> &'static Arc<Engine> {
    static ENGINE: OnceLock<Arc<Engine>> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let custom = CUSTOM_RULES_PATH
            .get()
            .and_then(|path| std::fs::read_to_string(path).ok());
        let set = build_filter_set(BUNDLED_RULES, custom.as_deref());
        Arc::new(Engine::new_with_filter_set(set))
    })
}

/// Returns `true` for internal schemes and loopback hosts that must never be
/// blocked, even if their paths match an ad/tracker pattern.
pub(crate) fn should_bypass(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return true;
    }

    const BYPASS_SCHEMES: &[&str] = &[
        "orbit://",
        "chrome-extension://",
        "chrome://",
        "devtools://",
        "about:",
        "data:",
        "blob:",
        "file://",
    ];
    if BYPASS_SCHEMES
        .iter()
        .any(|scheme| starts_with_ignore_ascii_case(trimmed, scheme))
    {
        return true;
    }

    if let Some(host) = extract_host(trimmed) {
        if host.eq_ignore_ascii_case("localhost")
            || ends_with_ignore_ascii_case(host, ".localhost")
            || host == "127.0.0.1"
            || host == "[::1]"
            || host == "::1"
        {
            return true;
        }
    }

    false
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn extract_host(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host_port.starts_with('[') {
        host_port
            .find(']')
            .map_or(host_port, |end| &host_port[..=end])
    } else if host_port == "::1" {
        "::1"
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    (!host.is_empty()).then_some(host)
}

/// Maps CEF's `ResourceType` to the Adblock Plus resource type string.
pub(crate) fn map_resource_type(resource_type: ResourceType) -> &'static str {
    if resource_type == ResourceType::SCRIPT {
        "script"
    } else if resource_type == ResourceType::IMAGE {
        "image"
    } else if resource_type == ResourceType::STYLESHEET {
        "stylesheet"
    } else if resource_type == ResourceType::XHR {
        "xmlhttprequest"
    } else if resource_type == ResourceType::SUB_FRAME {
        "sub_frame"
    } else if resource_type == ResourceType::FONT_RESOURCE {
        "font"
    } else if resource_type == ResourceType::MEDIA {
        "media"
    } else if resource_type == ResourceType::PING {
        "ping"
    } else {
        "other"
    }
}

/// Evaluates whether `url` should be blocked by the bundled ruleset.
pub(crate) fn should_block_url(
    url: &str,
    source_url: &str,
    resource_type: &str,
    method: &str,
) -> bool {
    if should_bypass(url) {
        return false;
    }
    let Ok(request) = Request::new(url, source_url, resource_type, method) else {
        return false;
    };
    global_engine()
        .check_network_request(&request)
        .should_block()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn blocks_known_ad_and_tracker_urls() {
        let source = "https://example.com/article";
        assert!(should_block_url(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            source,
            "script",
            "GET",
        ));
        assert!(should_block_url(
            "https://ad.doubleclick.net/ddm/ad/N1234.5678/B123;sz=300x250",
            source,
            "sub_frame",
            "GET",
        ));
        assert!(should_block_url(
            "https://www.google-analytics.com/analytics.js",
            source,
            "script",
            "GET",
        ));
        assert!(should_block_url(
            "https://www.googletagmanager.com/gtm.js?id=GTM-1234",
            source,
            "script",
            "GET",
        ));
        assert!(should_block_url(
            "https://connect.facebook.net/en_US/fbevents.js",
            source,
            "script",
            "GET",
        ));
        assert!(should_block_url(
            "https://example.com/ads/banner.js",
            source,
            "script",
            "GET",
        ));
    }

    #[test]
    fn allows_normal_urls() {
        let source = "https://example.com/";
        assert!(!should_block_url(
            "https://example.com/app.js",
            source,
            "script",
            "GET",
        ));
        assert!(!should_block_url(
            "https://cdn.example.com/styles/main.css",
            source,
            "stylesheet",
            "GET",
        ));
        assert!(!should_block_url(
            "https://api.github.com/repos/orbit/orbit",
            source,
            "xmlhttprequest",
            "GET",
        ));
    }

    #[test]
    fn bypass_list_never_blocks_even_with_ad_paths() {
        let source = "https://example.com/";
        for url in [
            "http://127.0.0.1:8080/ads/banner.js",
            "http://localhost:3000/pagead/js/adsbygoogle.js",
            "http://sub.localhost/doubleclick.net/tracker.js",
            "http://[::1]:9222/ads/pixel.gif",
            "chrome-extension://abcdef123456/ads/banner.js",
            "orbit://settings/ads/analytics.js",
            "chrome://inspect/ads/test.js",
            "devtools://devtools/ads/test.js",
            "about:blank",
            "data:text/javascript,ads",
            "blob:https://example.com/ads/123",
            "file:///tmp/ads/index.html",
        ] {
            assert!(
                !should_block_url(url, source, "script", "GET"),
                "expected bypass for {url}"
            );
        }
    }

    #[test]
    fn adblock_control_toggle_and_counter() {
        let control = AdblockControl::new(true);
        assert!(control.is_enabled());
        assert_eq!(control.blocked_count(), 0);

        control.increment_blocked();
        control.increment_blocked();
        assert_eq!(control.blocked_count(), 2);

        control.set_enabled(false);
        assert!(!control.is_enabled());
        assert_eq!(control.blocked_count(), 2);

        control.set_enabled(true);
        assert!(control.is_enabled());
    }

    #[test]
    fn matching_latency_1000_checks() {
        // Warm up the OnceLock engine before measuring per-check latency.
        assert!(!should_block_url(
            "https://example.com/warmup.js",
            "https://example.com/",
            "script",
            "GET",
        ));

        let samples = [
            ("https://example.com/app.js", "script"),
            (
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                "script",
            ),
            ("https://cdn.example.com/logo.png", "image"),
            ("https://www.google-analytics.com/collect", "ping"),
            ("https://api.example.com/v1/items", "xmlhttprequest"),
        ];

        let mut durations_ns = Vec::with_capacity(1000);
        for i in 0..1000 {
            let (url, rtype) = samples[i % samples.len()];
            let start = Instant::now();
            let _ = should_block_url(url, "https://example.com/", rtype, "GET");
            durations_ns.push(start.elapsed().as_nanos() as u64);
        }

        durations_ns.sort_unstable();
        let p95_ns = durations_ns[950];
        let p95_us = p95_ns as f64 / 1_000.0;
        let max_allowed_us = if cfg!(debug_assertions) { 500.0 } else { 100.0 };
        assert!(
            p95_us < max_allowed_us,
            "p95 matching latency {p95_us:.2}µs exceeded {max_allowed_us:.0}µs"
        );
    }

    #[test]
    fn custom_rules_merge_with_bundled_rules() {
        let set = build_filter_set(BUNDLED_RULES, Some("||custom-tracker.example^\n"));
        let engine = Engine::new_with_filter_set(set);
        let custom_req = Request::new(
            "https://custom-tracker.example/pixel.js",
            "https://example.com/",
            "script",
            "GET",
        )
        .unwrap();
        assert!(engine.check_network_request(&custom_req).should_block());
        let bundled_req = Request::new(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://example.com/",
            "script",
            "GET",
        )
        .unwrap();
        assert!(engine.check_network_request(&bundled_req).should_block());
    }
}
