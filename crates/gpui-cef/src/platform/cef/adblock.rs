//! Native `adblock-rust` network request filtering for CEF's IO thread.

use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, OnceLock, RwLock,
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
    page_blocked_count: AtomicU64,
}

impl Default for AdblockControl {
    fn default() -> Self {
        Self::new(true)
    }
}

impl AdblockControl {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            blocked_count: AtomicU64::new(0),
            page_blocked_count: AtomicU64::new(0),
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

    pub fn page_blocked_count(&self) -> u64 {
        self.page_blocked_count.load(Ordering::Relaxed)
    }

    pub fn reset_page_blocked(&self) {
        self.page_blocked_count.store(0, Ordering::Relaxed);
    }

    pub fn increment_blocked(&self) {
        self.blocked_count.fetch_add(1, Ordering::Relaxed);
        self.page_blocked_count.fetch_add(1, Ordering::Relaxed);
    }
}

const MAX_COSMETIC_SELECTORS: usize = 512;
const MAX_COSMETIC_SELECTOR_BYTES: usize = 512;
const MAX_GENERIC_COSMETIC_SELECTORS: usize = MAX_COSMETIC_SELECTORS * 2;
const MAX_CUSTOM_RULES_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CHECKED_URL_BYTES: usize = 16 * 1024;

static CUSTOM_RULES_PATH: OnceLock<PathBuf> = OnceLock::new();
static ADBLOCK_ALLOWLIST: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
static GENERIC_COSMETIC_SELECTORS: OnceLock<Vec<String>> = OnceLock::new();

pub const COSMETIC_REMOVE_JS: &str =
    "(function(){var s=document.getElementById('__orbit_adblock_cosmetic');if(s)s.remove();})();";

fn allowlist() -> &'static RwLock<HashSet<String>> {
    ADBLOCK_ALLOWLIST.get_or_init(|| RwLock::new(HashSet::new()))
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn strip_authority_host(after_scheme: &str) -> Option<&str> {
    let authority = after_scheme.split(['/', '?', '#', '\\']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host_port.starts_with('[') {
        host_port
            .find(']')
            .map_or(host_port, |end| &host_port[..=end])
    } else if host_port.matches(':').count() == 1 {
        host_port.split(':').next().unwrap_or(host_port)
    } else {
        host_port
    };
    (!host.is_empty()).then_some(host)
}

/// Normalizes a URL or bare host into a canonical lowercase host without
/// scheme, userinfo, port, or leading `www.`.
pub fn normalize_allowlist_host(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let after_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let host = strip_authority_host(after_scheme)?;
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    let normalized = lower.strip_prefix("www.").unwrap_or(&lower);
    if normalized.is_empty() || normalized.chars().any(char::is_whitespace) {
        return None;
    }
    Some(normalized.to_string())
}

/// Replaces the process-wide adblock per-site allowlist.
pub fn set_adblock_allowlist(hosts: impl IntoIterator<Item = String>) {
    let normalized: HashSet<String> = hosts
        .into_iter()
        .filter_map(|h| normalize_allowlist_host(&h))
        .collect();
    if let Ok(mut guard) = allowlist().write() {
        *guard = normalized;
    }
}

/// Returns `true` if `url_or_host` matches an allowlisted host or any of its
/// parent domains (e.g. `sub.example.com` matches `example.com`).
pub fn is_host_allowlisted(url_or_host: &str) -> bool {
    let Some(host) = normalize_allowlist_host(url_or_host) else {
        return false;
    };
    let Ok(guard) = allowlist().read() else {
        return false;
    };
    if guard.is_empty() {
        return false;
    }
    if guard.contains(&host) {
        return true;
    }
    let mut rest = host.as_str();
    while let Some((_, parent)) = rest.split_once('.') {
        if guard.contains(parent) {
            return true;
        }
        rest = parent;
    }
    false
}

fn sanitize_cosmetic_selector(selector: &str) -> Option<String> {
    let trimmed = selector.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_COSMETIC_SELECTOR_BYTES
        || selector.contains(['{', '}', ';', '@', '\\', '\0', '\r', '\n'])
        || trimmed.contains("/*")
        || trimmed.contains("*/")
        || trimmed.to_ascii_lowercase().contains("</style>")
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn parse_generic_cosmetic_selectors(
    rules: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    for raw_line in rules.lines() {
        if out.len() >= MAX_GENERIC_COSMETIC_SELECTORS {
            break;
        }
        let line = raw_line.trim();
        if let Some(selector) = line.strip_prefix("##") {
            if let Some(clean) = sanitize_cosmetic_selector(selector) {
                if seen.insert(clean.clone()) {
                    out.push(clean);
                }
            }
        }
    }
}

fn read_custom_rules_bounded<R: Read>(reader: R, max_bytes: u64) -> Option<String> {
    let mut buf = Vec::new();
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    let truncated = buf.len() as u64 > max_bytes;
    if truncated {
        buf.truncate(max_bytes as usize);
    }
    let mut text = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(err) if truncated && err.utf8_error().error_len().is_none() => {
            let valid_len = err.utf8_error().valid_up_to();
            let mut bytes = err.into_bytes();
            bytes.truncate(valid_len);
            String::from_utf8(bytes).ok()?
        }
        Err(_) => return None,
    };
    if truncated {
        if let Some(last_nl) = text.rfind('\n') {
            text.truncate(last_nl + 1);
        } else {
            text.clear();
        }
    }
    Some(text)
}

fn read_custom_rules(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    read_custom_rules_bounded(file, MAX_CUSTOM_RULES_BYTES)
}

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
            .and_then(|path| read_custom_rules(path));
        let _ = GENERIC_COSMETIC_SELECTORS.get_or_init(|| {
            let mut seen = HashSet::new();
            let mut selectors = Vec::new();
            parse_generic_cosmetic_selectors(BUNDLED_RULES, &mut seen, &mut selectors);
            if let Some(extra) = custom.as_deref() {
                parse_generic_cosmetic_selectors(extra, &mut seen, &mut selectors);
            }
            selectors
        });
        let set = build_filter_set(BUNDLED_RULES, custom.as_deref());
        Arc::new(Engine::new_with_filter_set(set))
    })
}

fn generic_cosmetic_selectors() -> &'static [String] {
    let _ = global_engine();
    GENERIC_COSMETIC_SELECTORS
        .get()
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// Returns cosmetic element-hiding CSS for `url`, or `None` when bypassed,
/// allowlisted, or no selectors apply.
pub fn cosmetic_css_for_url(url: &str) -> Option<String> {
    let url = truncate_utf8(url, MAX_CHECKED_URL_BYTES);
    if should_bypass(url) || is_host_allowlisted(url) {
        return None;
    }
    let res = global_engine().url_cosmetic_resources(url);
    let mut seen = HashSet::new();
    let mut selectors = Vec::new();

    for raw in &res.hide_selectors {
        if res.exceptions.contains(raw) {
            continue;
        }
        if let Some(clean) = sanitize_cosmetic_selector(raw) {
            if seen.insert(clean.clone()) {
                selectors.push(clean);
                if selectors.len() >= MAX_COSMETIC_SELECTORS {
                    break;
                }
            }
        }
    }

    if !res.generichide && selectors.len() < MAX_COSMETIC_SELECTORS {
        for generic in generic_cosmetic_selectors() {
            if res.exceptions.contains(generic) {
                continue;
            }
            if seen.insert(generic.clone()) {
                selectors.push(generic.clone());
                if selectors.len() >= MAX_COSMETIC_SELECTORS {
                    break;
                }
            }
        }
    }

    if selectors.is_empty() {
        return None;
    }
    Some(format!(
        "{} {{ display: none !important; }}",
        selectors.join(", ")
    ))
}

/// Builds an idempotent JS snippet that injects `css` into `<style id="__orbit_adblock_cosmetic">`.
pub fn cosmetic_injection_js(css: &str) -> String {
    let css_literal = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "(function(){{var id='__orbit_adblock_cosmetic';var s=document.getElementById(id);if(!s){{s=document.createElement('style');s.id=id;var p=document.head||document.documentElement;if(p)p.appendChild(s);}}s.textContent={css_literal};}})();"
    )
}

/// Returns `true` for internal schemes and loopback hosts that must never be
/// blocked, even if their paths match an ad/tracker pattern.
pub(crate) fn should_bypass(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return true;
    }

    const BYPASS_SCHEMES: &[&str] = &[
        "sedna://",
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
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

fn extract_host(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    strip_authority_host(rest)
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

/// Evaluates whether `url` should be blocked by the bundled ruleset,
/// assuming the caller has already checked [`should_bypass`].
pub(crate) fn should_block_checked(
    url: &str,
    source_url: &str,
    resource_type: &str,
    method: &str,
) -> bool {
    let url = truncate_utf8(url, MAX_CHECKED_URL_BYTES);
    let source_url = truncate_utf8(source_url, MAX_CHECKED_URL_BYTES);
    let Ok(request) = Request::new(url, source_url, resource_type, method) else {
        return false;
    };
    global_engine()
        .check_network_request(&request)
        .should_block()
}

/// Evaluates whether `url` should be blocked by the bundled ruleset.
#[cfg(test)]
pub(crate) fn should_block_url(
    url: &str,
    source_url: &str,
    resource_type: &str,
    method: &str,
) -> bool {
    if should_bypass(url) {
        return false;
    }
    should_block_checked(url, source_url, resource_type, method)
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
    fn blocks_expanded_ad_exchanges_trackers_and_cmp_domains() {
        let source = "https://news.example.com/story";
        let cases = [
            ("https://ib.adnxs.com/ut/v3/prebid", "xmlhttprequest"),
            (
                "https://fastlane.rubiconproject.com/a/api/fastlane.json",
                "xmlhttprequest",
            ),
            (
                "https://hbopenbid.pubmatic.com/translator?source=prebid-client",
                "xmlhttprequest",
            ),
            (
                "https://bidder.criteo.com/cdb?profileId=230",
                "xmlhttprequest",
            ),
            ("https://cdn.taboola.com/libtrc/impl.js", "script"),
            ("https://widgets.outbrain.com/outbrain.js", "script"),
            ("https://cdn-sic.33across.com/1/sic.js", "script"),
            ("https://cdn.adpushup.com/42/adpushup.js", "script"),
            ("https://cdn.doubleverify.com/dvtp_src.js", "script"),
            ("https://pixel.adsafeprotected.com/jload", "script"),
            ("https://z.moatads.com/wrapper.js", "script"),
            (
                "https://cdn.mxpnl.com/libs/mixpanel-2-latest.min.js",
                "script",
            ),
            (
                "https://cdn.amplitude.com/libs/amplitude-8.0.0-min.gz.js",
                "script",
            ),
            ("https://static.hotjar.com/c/hotjar-12345.js", "script"),
            ("https://edge.fullstory.com/s/fs.js", "script"),
            ("https://us-assets.i.posthog.com/static/array.js", "script"),
            (
                "https://cdn.cookielaw.org/scripttemplates/otSDKStub.js",
                "script",
            ),
            ("https://consent.cookiebot.com/uc.js", "script"),
            ("https://bat.bing.com/bat.js", "script"),
            (
                "https://analytics.tiktok.com/i18n/pixel/events.js",
                "script",
            ),
            ("https://sc-static.net/scevent.min.js", "script"),
            ("https://px.ads.linkedin.com/collect/?pid=123", "image"),
            ("https://alb.reddit.com/rp.gif", "image"),
            (
                "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
                "script",
            ),
        ];
        for (url, rtype) in cases {
            assert!(
                should_block_url(url, source, rtype, "GET"),
                "expected expanded ruleset to block {url} ({rtype})"
            );
        }
    }

    #[test]
    fn allows_legitimate_sites_cdns_apis_and_auth_flows() {
        let cases = [
            (
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                "https://en.wikipedia.org/",
                "document",
            ),
            (
                "https://upload.wikimedia.org/wikipedia/commons/d/d5/Rust_logo.svg",
                "https://en.wikipedia.org/",
                "image",
            ),
            (
                "https://doc.rust-lang.org/std/vec/struct.Vec.html",
                "https://doc.rust-lang.org/",
                "document",
            ),
            (
                "https://docs.rs/tokio/latest/tokio/",
                "https://docs.rs/",
                "document",
            ),
            (
                "https://crates.io/api/v1/crates/serde",
                "https://crates.io/",
                "xmlhttprequest",
            ),
            (
                "https://github.com/zed-industries/zed",
                "https://github.com/",
                "document",
            ),
            (
                "https://raw.githubusercontent.com/rust-lang/rust/master/README.md",
                "https://github.com/",
                "xmlhttprequest",
            ),
            (
                "https://js.stripe.com/v3/",
                "https://shop.example.com/",
                "script",
            ),
            (
                "https://api.stripe.com/v1/payment_intents",
                "https://shop.example.com/",
                "xmlhttprequest",
            ),
            ("https://vite.dev/guide/", "https://vite.dev/", "document"),
            ("https://astro.build/", "https://astro.build/", "document"),
            (
                "https://accounts.google.com/o/oauth2/v2/auth",
                "https://app.example.com/",
                "document",
            ),
            (
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                "https://app.example.com/",
                "document",
            ),
            (
                "https://appleid.apple.com/auth/authorize",
                "https://app.example.com/",
                "document",
            ),
            (
                "https://cdn.jsdelivr.net/npm/react@18/umd/react.production.min.js",
                "https://app.example.com/",
                "script",
            ),
            (
                "https://cdnjs.cloudflare.com/ajax/libs/lodash.js/4.17.21/lodash.min.js",
                "https://app.example.com/",
                "script",
            ),
            (
                "https://fonts.googleapis.com/css2?family=Inter",
                "https://app.example.com/",
                "stylesheet",
            ),
            (
                "https://fonts.gstatic.com/s/inter/v13/font.woff2",
                "https://app.example.com/",
                "font",
            ),
            (
                "http://localhost:5173/@vite/client",
                "http://localhost:5173/",
                "script",
            ),
            (
                "http://127.0.0.1:4321/_astro/client.js",
                "http://127.0.0.1:4321/",
                "script",
            ),
        ];
        for (url, source, rtype) in cases {
            assert!(
                !should_block_url(url, source, rtype, "GET"),
                "expected legitimate URL to be allowed: {url} (from {source})"
            );
        }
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
            "sedna://settings/ads/analytics.js",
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

    static ALLOWLIST_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn adblock_control_tracks_and_resets_page_blocked_count() {
        let control = AdblockControl::new(true);
        assert_eq!(control.page_blocked_count(), 0);
        control.increment_blocked();
        control.increment_blocked();
        assert_eq!(control.blocked_count(), 2);
        assert_eq!(control.page_blocked_count(), 2);
        control.reset_page_blocked();
        assert_eq!(control.page_blocked_count(), 0);
        assert_eq!(control.blocked_count(), 2);
    }

    #[test]
    fn normalize_allowlist_host_strips_url_parts_and_rejects_invalid() {
        assert_eq!(
            normalize_allowlist_host("https://user:pass@www.Example.COM:8443/path?a=1#h"),
            Some("example.com".to_string())
        );
        assert_eq!(
            normalize_allowlist_host("www.sub.example.com"),
            Some("sub.example.com".to_string())
        );
        assert_eq!(normalize_allowlist_host(""), None);
        assert_eq!(normalize_allowlist_host("   "), None);
        assert_eq!(normalize_allowlist_host("bad host.com"), None);
        assert_eq!(normalize_allowlist_host("https://"), None);
    }

    #[test]
    fn allowlist_matches_exact_and_parent_domains() {
        let _guard = ALLOWLIST_TEST_LOCK.lock().unwrap();
        set_adblock_allowlist(["https://www.Example.com/foo".to_string()]);
        assert!(is_host_allowlisted("example.com"));
        assert!(is_host_allowlisted("https://sub.example.com/article"));
        assert!(!is_host_allowlisted("notexample.com"));
        set_adblock_allowlist(std::iter::empty());
    }

    #[test]
    fn cosmetic_css_respects_bypass_allowlist_and_sanitization() {
        let _guard = ALLOWLIST_TEST_LOCK.lock().unwrap();
        set_adblock_allowlist(std::iter::empty());

        assert_eq!(cosmetic_css_for_url("sedna://settings"), None);
        assert_eq!(cosmetic_css_for_url("http://localhost:3000/"), None);

        let css = cosmetic_css_for_url("https://news.example.com/story")
            .expect("expected cosmetic CSS for normal https page");
        assert!(css.contains(".adsbygoogle"));
        assert!(css.ends_with(" { display: none !important; }"));

        set_adblock_allowlist(["example.com".to_string()]);
        assert_eq!(cosmetic_css_for_url("https://news.example.com/story"), None);
        set_adblock_allowlist(std::iter::empty());

        assert_eq!(
            sanitize_cosmetic_selector(".ok[data-ad]"),
            Some(".ok[data-ad]".to_string())
        );
        assert_eq!(sanitize_cosmetic_selector(".bad{color:red}"), None);
        assert_eq!(sanitize_cosmetic_selector(".bad</STYLE>"), None);
        assert_eq!(sanitize_cosmetic_selector(".bad\0"), None);
        assert_eq!(sanitize_cosmetic_selector(".bad\n"), None);
        assert_eq!(sanitize_cosmetic_selector(".bad\r"), None);
    }

    #[test]
    fn cosmetic_injection_and_removal_js_are_safe() {
        let js = cosmetic_injection_js(".adsbygoogle { display: none !important; }");
        assert!(js.contains("__orbit_adblock_cosmetic"));
        assert!(js.contains("createElement('style')"));
        assert!(js.contains("s.textContent="));
        assert!(!js.contains("innerHTML"));
        assert!(COSMETIC_REMOVE_JS.contains("__orbit_adblock_cosmetic"));
        assert!(COSMETIC_REMOVE_JS.contains("remove()"));
    }

    #[test]
    fn non_ascii_utf8_host_does_not_panic_in_bypass_or_suffix_check() {
        assert!(!ends_with_ignore_ascii_case("中aaaaaaaa", ".localhost"));
        assert!(!should_bypass("foo://中aaaaaaaa/"));
        assert!(ends_with_ignore_ascii_case("测试.LocalHost", ".localhost"));
        assert!(should_bypass("https://测试.LOCALHOST/path"));
        assert!(!should_bypass("https://中.example/path"));
    }

    #[test]
    fn sanitize_cosmetic_selector_rejects_css_injection_and_overlong_selectors() {
        assert_eq!(
            sanitize_cosmetic_selector(r#"@import url("https://attacker.example/x.css"); .ad"#),
            None
        );
        assert_eq!(sanitize_cosmetic_selector("@media screen"), None);
        assert_eq!(sanitize_cosmetic_selector(".ad; body"), None);
        assert_eq!(sanitize_cosmetic_selector(".ad /* comment */"), None);
        assert_eq!(sanitize_cosmetic_selector(".ad */"), None);
        assert_eq!(sanitize_cosmetic_selector(r".ad\00003b"), None);

        let at_limit = format!(".{}", "a".repeat(MAX_COSMETIC_SELECTOR_BYTES - 1));
        assert_eq!(at_limit.len(), MAX_COSMETIC_SELECTOR_BYTES);
        assert_eq!(sanitize_cosmetic_selector(&at_limit), Some(at_limit));

        let over_limit = format!(".{}", "a".repeat(MAX_COSMETIC_SELECTOR_BYTES));
        assert_eq!(over_limit.len(), MAX_COSMETIC_SELECTOR_BYTES + 1);
        assert_eq!(sanitize_cosmetic_selector(&over_limit), None);
    }

    #[test]
    fn parse_generic_cosmetic_selectors_enforces_cap() {
        let mut rules = String::new();
        for i in 0..(MAX_GENERIC_COSMETIC_SELECTORS + 25) {
            rules.push_str(&format!("##.ad-slot-{i}\n"));
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        parse_generic_cosmetic_selectors(&rules, &mut seen, &mut out);
        assert_eq!(out.len(), MAX_GENERIC_COSMETIC_SELECTORS);
    }

    #[test]
    fn overlong_urls_are_truncated_and_still_checked() {
        let _guard = ALLOWLIST_TEST_LOCK.lock().unwrap();
        set_adblock_allowlist(std::iter::empty());

        let long_ad_url = format!(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js?q={}",
            "中".repeat(MAX_CHECKED_URL_BYTES)
        );
        let long_source_url = format!(
            "https://example.com/article?pad={}",
            "a".repeat(MAX_CHECKED_URL_BYTES)
        );
        assert!(long_ad_url.len() > MAX_CHECKED_URL_BYTES);
        assert!(long_source_url.len() > MAX_CHECKED_URL_BYTES);
        assert!(should_block_checked(
            &long_ad_url,
            &long_source_url,
            "script",
            "GET",
        ));
        assert!(should_block_url(
            &long_ad_url,
            &long_source_url,
            "script",
            "GET",
        ));

        let long_page_url = format!(
            "https://news.example.com/{}",
            "中".repeat(MAX_CHECKED_URL_BYTES)
        );
        assert!(long_page_url.len() > MAX_CHECKED_URL_BYTES);
        let css = cosmetic_css_for_url(&long_page_url)
            .expect("expected cosmetic CSS for overlong https page");
        assert!(css.contains(".adsbygoogle"));
    }

    #[test]
    fn backslash_before_userinfo_does_not_bypass_or_allowlist() {
        let _guard = ALLOWLIST_TEST_LOCK.lock().unwrap();
        let sneaky = "https://tracker.evil.com\\@localhost/";
        assert!(!should_bypass(sneaky));
        assert_eq!(
            normalize_allowlist_host(sneaky),
            Some("tracker.evil.com".to_string())
        );

        set_adblock_allowlist(["localhost".to_string()]);
        assert!(!is_host_allowlisted(sneaky));
        set_adblock_allowlist(std::iter::empty());
    }

    #[test]
    fn custom_rules_reader_enforces_byte_cap_and_utf8_boundary() {
        let input = "||first.example^\n||中文.example^\n||third.example^\n";
        // Truncate right in the middle of the multi-byte UTF-8 character '中'.
        let cap = "||first.example^\n||".len() as u64 + 1;
        let out = read_custom_rules_bounded(input.as_bytes(), cap).expect("valid prefix");
        assert_eq!(out, "||first.example^\n");

        // Exact `max_bytes` file without a trailing newline is preserved intact.
        let exact = "||exact.example^";
        let exact_out = read_custom_rules_bounded(exact.as_bytes(), exact.len() as u64)
            .expect("exact-cap file should be preserved");
        assert_eq!(exact_out, exact);

        // Overlong single-line file without a newline is cleared rather than keeping a partial rule.
        let single_line = "||overlong-single-line.example^";
        let cleared = read_custom_rules_bounded(single_line.as_bytes(), 10)
            .expect("overlong single-line file should return empty string");
        assert_eq!(cleared, "");
    }
}
