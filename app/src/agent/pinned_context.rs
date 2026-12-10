//! Live MCP Resource registry (`sedna://context/pinned`) backed by `dirty_epoch` caching.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{App, Global, Task, WindowHandle};
use gpui_cef::devtools::DevToolsFfi;
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::{
    agent::page::{Page, Trouble},
    browser::BrowserWindow,
    markdown::{
        build_extract_expression, cap_markdown_bytes, extract_payload_to_markdown,
        fallback_to_markdown, MAX_MARKDOWN_BYTES,
    },
};

pub const PINNED_URI: &str = "sedna://context/pinned";

const EVAL_TIMEOUT: Duration = Duration::from_secs(5);

fn trouble_text(err: Trouble) -> String {
    match err {
        Trouble::Failed(msg) | Trouble::Covered(msg) => msg,
        Trouble::Gone => "the page is no longer available".to_string(),
    }
}

#[derive(Clone)]
pub struct PinnedTabContext {
    pub tab_id: u64,
    pub window: WindowHandle<BrowserWindow>,
    pub space_id: u64,
    pub title: String,
    pub url: String,
    #[allow(dead_code)]
    pub pinned_at_ms: u64,
    pub cached_epoch: u64,
    pub cached_url: String,
    pub cached_markdown: Option<String>,
}

#[derive(Default)]
pub struct PinnedContextRegistry {
    entries: Vec<PinnedTabContext>,
}

impl Global for PinnedContextRegistry {}

pub fn init(cx: &mut App) {
    if !cx.has_global::<PinnedContextRegistry>() {
        cx.set_global(PinnedContextRegistry::default());
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Toggles whether `tab_id` is pinned for agent MCP context. Returns `true` if
/// now pinned, `false` if unpinned.
pub fn toggle_pin(
    tab_id: u64,
    window: WindowHandle<BrowserWindow>,
    space_id: u64,
    title: String,
    url: String,
    cx: &mut App,
) -> bool {
    init(cx);
    let reg = cx.global_mut::<PinnedContextRegistry>();
    if let Some(pos) = reg.entries.iter().position(|entry| entry.tab_id == tab_id) {
        reg.entries.remove(pos);
        return false;
    }
    reg.entries.push(PinnedTabContext {
        tab_id,
        window,
        space_id,
        title,
        url,
        pinned_at_ms: now_ms(),
        cached_epoch: 0,
        cached_url: String::new(),
        cached_markdown: None,
    });
    true
}

/// Removes `tab_id` from the pinned context registry if present.
pub fn unpin(tab_id: u64, cx: &mut App) {
    if cx.has_global::<PinnedContextRegistry>() {
        cx.global_mut::<PinnedContextRegistry>()
            .entries
            .retain(|entry| entry.tab_id != tab_id);
    }
}

/// Whether `tab_id` is currently pinned for agent MCP context.
pub fn is_pinned(tab_id: u64, cx: &App) -> bool {
    cx.try_global::<PinnedContextRegistry>()
        .is_some_and(|reg| reg.entries.iter().any(|entry| entry.tab_id == tab_id))
}

fn prune_closed(cx: &mut App) {
    if !cx.has_global::<PinnedContextRegistry>() {
        return;
    }
    let current = cx.global::<PinnedContextRegistry>().entries.clone();
    let mut kept = Vec::with_capacity(current.len());
    for mut entry in current {
        let live = entry
            .window
            .read(cx)
            .ok()
            .and_then(|win| win.tab_context_snapshot(entry.tab_id, cx));
        if let Some((space_id, title, url, _)) = live {
            entry.space_id = space_id;
            entry.title = title;
            entry.url = url;
            kept.push(entry);
        }
    }
    cx.global_mut::<PinnedContextRegistry>().entries = kept;
}

/// Lists MCP resource descriptors for pinned browser context. Always includes
/// `sedna://context/pinned` and one `sedna://context/pinned/<tab_id>` per
/// currently pinned tab after pruning closed tabs.
pub fn list_descriptors(cx: &mut App) -> Vec<Value> {
    init(cx);
    prune_closed(cx);
    let entries = &cx.global::<PinnedContextRegistry>().entries;
    let mut out = Vec::with_capacity(1 + entries.len());
    out.push(json!({
        "uri": PINNED_URI,
        "name": "Pinned Browser Context",
        "description": "Live Markdown snapshot of tabs pinned for agent context in Sedna.",
        "mimeType": "text/markdown",
    }));
    for entry in entries {
        let name = if entry.title.trim().is_empty() {
            format!("Pinned Tab {}", entry.tab_id)
        } else {
            entry.title.clone()
        };
        out.push(json!({
            "uri": format!("{PINNED_URI}/{}", entry.tab_id),
            "name": name,
            "description": format!("Live Markdown from {}", entry.url),
            "mimeType": "text/markdown",
        }));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceTarget {
    All,
    Tab(u64),
}

fn parse_uri(uri: &str) -> Option<ResourceTarget> {
    if uri == PINNED_URI {
        return Some(ResourceTarget::All);
    }
    let rest = uri.strip_prefix("sedna://context/pinned/")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u64>().ok().map(ResourceTarget::Tab)
}

fn empty_instructions_markdown() -> String {
    "# Pinned Context\n\n\
     No tabs are currently pinned for agent context in Sedna.\n\n\
     To pin a tab, open the Command Bar (`Cmd+K`) and run **Pin Page for Agents (MCP)**, \
     or right-click a tab in the sidebar.\n"
        .to_string()
}

struct EvalJob {
    tab_id: u64,
    title: String,
    url: String,
    epoch: u64,
    target_id: String,
    ffi: Option<Arc<DevToolsFfi>>,
}

enum TabResolution {
    Ready { tab_id: u64, markdown: String },
    Pending(EvalJob),
}

struct EvalResult {
    epoch: u64,
    url: String,
    markdown: String,
    cacheable: bool,
}

fn update_cache_slot(
    cached_epoch: &mut u64,
    cached_url: &mut String,
    cached_markdown: &mut Option<String>,
    res: &EvalResult,
) {
    if res.cacheable {
        *cached_epoch = res.epoch;
        *cached_url = res.url.clone();
        *cached_markdown = Some(res.markdown.clone());
    }
}

fn format_combined_markdown(target: ResourceTarget, items: &[(u64, String)]) -> String {
    match target {
        ResourceTarget::Tab(_) => items.first().map(|(_, md)| md.clone()).unwrap_or_default(),
        ResourceTarget::All => {
            if items.len() == 1 {
                return items[0].1.clone();
            }
            let joined = items
                .iter()
                .map(|(_, md)| md.as_str())
                .collect::<Vec<_>>()
                .join("\n\n---\n\n");
            cap_markdown_bytes(joined, MAX_MARKDOWN_BYTES)
        }
    }
}

/// Reads `sedna://context/pinned` or `sedna://context/pinned/<tab_id>`,
/// returning cached Markdown when `dirty_epoch` and `url` match, or evaluating
/// silently via stealth-safe `DevToolsFfi` `Runtime.evaluate`.
pub fn read_resource(uri: &str, cx: &mut App) -> Task<Result<Value, Error>> {
    let Some(target) = parse_uri(uri) else {
        return Task::ready(Err(Error::new(
            code::BAD_REQUEST,
            format!("Unknown resource URI: {uri}"),
        )));
    };
    init(cx);
    prune_closed(cx);

    let entries: Vec<PinnedTabContext> = {
        let reg = cx.global::<PinnedContextRegistry>();
        match target {
            ResourceTarget::All => reg.entries.clone(),
            ResourceTarget::Tab(tab_id) => reg
                .entries
                .iter()
                .filter(|entry| entry.tab_id == tab_id)
                .cloned()
                .collect(),
        }
    };

    if entries.is_empty() {
        return match target {
            ResourceTarget::All => Task::ready(Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": empty_instructions_markdown(),
                }]
            }))),
            ResourceTarget::Tab(tab_id) => Task::ready(Err(Error::new(
                code::BAD_REQUEST,
                format!("Pinned tab {tab_id} is not pinned or was closed."),
            ))),
        };
    }

    let mut resolutions: Vec<TabResolution> = Vec::with_capacity(entries.len());
    let mut need_eval = false;

    for entry in entries {
        let snapshot = entry
            .window
            .read(cx)
            .ok()
            .and_then(|win| win.tab_context_snapshot(entry.tab_id, cx));
        let Some((_, live_title, live_tab_url, webview)) = snapshot else {
            continue;
        };
        let Some(webview) = webview else {
            let md = entry.cached_markdown.unwrap_or_else(|| {
                fallback_to_markdown(&live_title, &live_tab_url, None, "(Tab is unloaded.)")
            });
            resolutions.push(TabResolution::Ready {
                tab_id: entry.tab_id,
                markdown: md,
            });
            continue;
        };
        let wv = webview.read(cx);
        let live_epoch = wv.renderer_bridge().dirty_epoch();
        let wv_url = wv.url();
        let live_url = if wv_url.is_empty() {
            live_tab_url
        } else {
            wv_url
        };
        if entry.cached_epoch == live_epoch && entry.cached_url == live_url {
            if let Some(cached) = entry.cached_markdown {
                resolutions.push(TabResolution::Ready {
                    tab_id: entry.tab_id,
                    markdown: cached,
                });
                continue;
            }
        }
        let Some(target_id) = wv.target_id() else {
            let md = fallback_to_markdown(&live_title, &live_url, None, "");
            resolutions.push(TabResolution::Ready {
                tab_id: entry.tab_id,
                markdown: md,
            });
            continue;
        };
        need_eval = true;
        resolutions.push(TabResolution::Pending(EvalJob {
            tab_id: entry.tab_id,
            title: live_title,
            url: live_url,
            epoch: live_epoch,
            target_id,
            ffi: wv.devtools_ffi(),
        }));
    }

    if !need_eval {
        let items: Vec<(u64, String)> = resolutions
            .into_iter()
            .filter_map(|r| match r {
                TabResolution::Ready { tab_id, markdown } => Some((tab_id, markdown)),
                TabResolution::Pending(_) => None,
            })
            .collect();
        let combined = format_combined_markdown(target, &items);
        return Task::ready(Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": combined,
            }]
        })));
    }

    let uri_owned = uri.to_string();
    let jobs: Vec<EvalJob> = resolutions
        .iter()
        .filter_map(|r| match r {
            TabResolution::Pending(job) => Some(EvalJob {
                tab_id: job.tab_id,
                title: job.title.clone(),
                url: job.url.clone(),
                epoch: job.epoch,
                target_id: job.target_id.clone(),
                ffi: job.ffi.clone(),
            }),
            TabResolution::Ready { .. } => None,
        })
        .collect();
    let order: Vec<(u64, Option<String>)> = resolutions
        .into_iter()
        .map(|r| match r {
            TabResolution::Ready { tab_id, markdown } => (tab_id, Some(markdown)),
            TabResolution::Pending(job) => (job.tab_id, None),
        })
        .collect();

    cx.spawn(async move |cx| {
        let expr = build_extract_expression(false);
        let evaluated = cx
            .background_executor()
            .spawn(async move {
                let mut results: HashMap<u64, EvalResult> = HashMap::new();
                for job in jobs {
                    let (markdown, cacheable) = match Page::attach_with_ffi(&job.target_id, job.ffi)
                    {
                        Ok(page) => match page.eval(&expr, EVAL_TIMEOUT) {
                            Ok(payload) => (
                                extract_payload_to_markdown(&payload, &job.title, &job.url, false),
                                true,
                            ),
                            Err(err) => (
                                fallback_to_markdown(
                                    &job.title,
                                    &job.url,
                                    None,
                                    &format!("(Extraction failed: {})", trouble_text(err)),
                                ),
                                false,
                            ),
                        },
                        Err(err) => (
                            fallback_to_markdown(
                                &job.title,
                                &job.url,
                                None,
                                &format!("(Failed to attach DevTools: {err})"),
                            ),
                            false,
                        ),
                    };
                    results.insert(
                        job.tab_id,
                        EvalResult {
                            epoch: job.epoch,
                            url: job.url,
                            markdown,
                            cacheable,
                        },
                    );
                }
                results
            })
            .await;

        let combined = cx.update(|cx| {
            if cx.has_global::<PinnedContextRegistry>() {
                let reg = cx.global_mut::<PinnedContextRegistry>();
                for entry in &mut reg.entries {
                    if let Some(res) = evaluated.get(&entry.tab_id) {
                        update_cache_slot(
                            &mut entry.cached_epoch,
                            &mut entry.cached_url,
                            &mut entry.cached_markdown,
                            res,
                        );
                    }
                }
            }
            let items: Vec<(u64, String)> = order
                .into_iter()
                .map(|(tab_id, ready)| {
                    let md = ready
                        .or_else(|| evaluated.get(&tab_id).map(|res| res.markdown.clone()))
                        .unwrap_or_default();
                    (tab_id, md)
                })
                .collect();
            format_combined_markdown(target, &items)
        });

        Ok(json!({
            "contents": [{
                "uri": uri_owned,
                "mimeType": "text/markdown",
                "text": combined,
            }]
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_uri_accepts_pinned_root_and_tab_ids() {
        assert_eq!(
            parse_uri("sedna://context/pinned"),
            Some(ResourceTarget::All)
        );
        assert_eq!(
            parse_uri("sedna://context/pinned/42"),
            Some(ResourceTarget::Tab(42))
        );
        assert_eq!(parse_uri("sedna://context/pinned/"), None);
        assert_eq!(parse_uri("sedna://context/pinned/abc"), None);
        assert_eq!(parse_uri("sedna://other"), None);
    }

    #[test]
    fn failed_extraction_is_not_cached_and_recovers_on_retry() {
        let mut cached_epoch = 0;
        let mut cached_url = String::new();
        let mut cached_markdown = None;

        // Transient failure must not populate the cache.
        update_cache_slot(
            &mut cached_epoch,
            &mut cached_url,
            &mut cached_markdown,
            &EvalResult {
                epoch: 7,
                url: "https://example.com".to_string(),
                markdown: "(Extraction failed: timed out)".to_string(),
                cacheable: false,
            },
        );
        assert_eq!(cached_epoch, 0);
        assert!(cached_url.is_empty());
        assert!(cached_markdown.is_none());

        // Subsequent success populates the cache.
        update_cache_slot(
            &mut cached_epoch,
            &mut cached_url,
            &mut cached_markdown,
            &EvalResult {
                epoch: 7,
                url: "https://example.com".to_string(),
                markdown: "# Hello\n".to_string(),
                cacheable: true,
            },
        );
        assert_eq!(cached_epoch, 7);
        assert_eq!(cached_url, "https://example.com");
        assert_eq!(cached_markdown.as_deref(), Some("# Hello\n"));

        // A later failure at a newer epoch must not overwrite the prior cache entry
        // or claim the newer epoch is cached.
        update_cache_slot(
            &mut cached_epoch,
            &mut cached_url,
            &mut cached_markdown,
            &EvalResult {
                epoch: 8,
                url: "https://example.com".to_string(),
                markdown: "(Failed to attach DevTools: busy)".to_string(),
                cacheable: false,
            },
        );
        assert_eq!(cached_epoch, 7);
        assert_eq!(cached_markdown.as_deref(), Some("# Hello\n"));
    }
}
