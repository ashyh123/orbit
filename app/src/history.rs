//! Chromium's history, as the command bar uses it.
//!
//! Pure entry parsing, merging, ranking, top-sites, and inline completion live
//! in [`orbit_core::history`]; this module keeps the per-profile GPUI cache and
//! browser/import bridges.

use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Context, Entity, Global};
use serde_json::Value;

pub use orbit_core::history::{
    inline_completion, merge, now_ms, parse, rank, top_sites_at, Completion, Entry,
};

const RECENT_DAYS: u64 = 90;
const RECENT_LIMIT: u32 = 2000;
const QUERY_LIMIT: u32 = 50;
const REFRESH_EVERY: Duration = Duration::from_secs(60);
const DAY_MS: f64 = 86_400_000.;

/// The app's copies of history, by profile key.
pub struct History {
    copies: HashMap<String, Copy>,
}

/// What is known of one profile's history.
#[derive(Default)]
struct Copy {
    entries: Vec<Entry>,
    recent: OnceCell<Vec<usize>>,
    refreshed: Option<Instant>,
}

impl Copy {
    fn edit(&mut self) -> &mut Vec<Entry> {
        self.recent.take();
        &mut self.entries
    }

    fn recent_indices(&self, limit: usize) -> Vec<usize> {
        let mut indices: Vec<_> = (0..self.entries.len()).collect();
        let newest_first = |&a: &usize, &b: &usize| {
            self.entries[b]
                .last_visit
                .total_cmp(&self.entries[a].last_visit)
                .then_with(|| a.cmp(&b))
        };
        if indices.len() > limit {
            indices.select_nth_unstable_by(limit, newest_first);
            indices.truncate(limit);
        }
        indices.sort_unstable_by(newest_first);
        indices
    }
}

struct HistoryHandle(Entity<History>);
impl Global for HistoryHandle {}

impl History {
    pub fn init(cx: &mut App) {
        let history = cx.new(|_| Self {
            copies: HashMap::new(),
        });
        cx.set_global(HistoryHandle(history));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<HistoryHandle>().0.clone()
    }

    /// What is known of a profile's history.
    pub fn entries(&self, profile: &str) -> &[Entry] {
        self.copies
            .get(profile)
            .map_or(&[], |copy| copy.entries.as_slice())
    }

    /// Up to `limit` most recently visited entries for `profile`, newest first.
    pub fn recent(&self, profile: &str, limit: usize) -> Vec<Entry> {
        const CACHED: usize = 16;
        let Some(copy) = self.copies.get(profile) else {
            return Vec::new();
        };
        if limit == 0 {
            return Vec::new();
        }
        let indices = if limit <= CACHED {
            copy.recent.get_or_init(|| copy.recent_indices(CACHED))
        } else {
            &copy.recent_indices(limit)
        };
        indices
            .iter()
            .take(limit)
            .map(|&i| copy.entries[i].clone())
            .collect()
    }

    /// Up to `limit` most frecent sites for `profile`, aggregated per host.
    pub fn top_sites(&self, profile: &str, limit: usize) -> Vec<Entry> {
        let Some(copy) = self.copies.get(profile) else {
            return Vec::new();
        };
        if limit == 0 {
            return Vec::new();
        }
        top_sites_at(&copy.entries, now_ms(), limit)
    }

    pub fn add(&mut self, profile: &str, found: Vec<Entry>, cx: &mut Context<Self>) {
        let copy = self.copies.entry(profile.to_string()).or_default();
        merge(copy.edit(), found);
        cx.notify();
    }

    /// Adds pages from imported history. They only fill in what Chromium has
    /// not said: its own word on a page is newer.
    pub fn add_imported(&mut self, profile: &str, found: Vec<Entry>, cx: &mut Context<Self>) {
        let copy = self.copies.entry(profile.to_string()).or_default();
        let known: HashSet<&str> = copy.entries.iter().map(|e| e.url.as_str()).collect();
        let found: Vec<Entry> = found
            .into_iter()
            .filter(|entry| !known.contains(entry.url.as_str()))
            .collect();
        if !found.is_empty() {
            merge(copy.edit(), found);
            cx.notify();
        }
    }

    /// Brings a profile's copy up to date, unless it just was.
    pub fn refresh(&mut self, profile: &str, cx: &App) {
        let copy = self.copies.entry(profile.to_string()).or_default();
        if copy
            .refreshed
            .is_some_and(|last| last.elapsed() <= REFRESH_EVERY)
        {
            return;
        }
        let since = now_ms() - RECENT_DAYS as f64 * DAY_MS;
        if request(profile, "", since, RECENT_LIMIT, cx) {
            copy.refreshed = Some(Instant::now());
            bring_imported(profile, "", RECENT_LIMIT, cx);
        }
    }

    /// Forgets a page in a profile: in the copy at once, and in Chromium.
    pub fn forget(&mut self, profile: &str, url: &str, cx: &mut Context<Self>) {
        if let Some(copy) = self.copies.get_mut(profile) {
            copy.edit().retain(|entry| entry.url != url);
        }
        let address = Value::from(url);
        crate::browser::eval_in_core_of(profile, &format!("window.__orbitForget?.({address})"), cx);
        let url = url.to_string();
        cx.background_spawn(async move { crate::browser_import::history::forget_url(&url) })
            .detach();
        cx.notify();
    }

    /// Forgets everything, because something was deleted, and asks again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let profiles: Vec<String> = self.copies.keys().cloned().collect();
        self.copies.clear();
        for profile in profiles {
            self.refresh(&profile, cx);
        }
        cx.notify();
    }
}

fn request(profile: &str, text: &str, since: f64, limit: u32, cx: &App) -> bool {
    let text = Value::from(text);
    crate::browser::eval_in_core_of(
        profile,
        &format!("window.__orbitHistory?.({text}, {since}, {limit})"),
        cx,
    )
}

/// Looks further back for a query, however long ago it was visited.
pub fn request_query(profile: &str, query: &str, cx: &App) {
    request(profile, query, 0., QUERY_LIMIT, cx);
    bring_imported(profile, query, QUERY_LIMIT, cx);
}

fn bring_imported(profile: &str, query: &str, limit: u32, cx: &App) {
    let (profile, query) = (profile.to_string(), query.to_string());
    cx.spawn(async move |cx| {
        let found =
            cx.background_executor()
                .spawn({
                    let profile = profile.clone();
                    async move {
                        crate::browser_import::history::search(&profile, &query, limit as usize)
                    }
                })
                .await;
        let entries: Vec<Entry> = found
            .iter()
            .filter_map(|page| {
                Entry::new(
                    &page.url,
                    &page.title,
                    page.visits,
                    page.typed,
                    page.last_visit as f64,
                )
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        cx.update(|cx| {
            History::global(cx).update(cx, |history, cx| {
                history.add_imported(&profile, entries, cx)
            })
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_800_000_000_000.;

    fn entry(url: &str, title: &str, visits: u32, typed: u32, days_ago: f64) -> Entry {
        Entry::new(url, title, visits, typed, NOW - days_ago * DAY_MS).unwrap()
    }

    #[test]
    fn recent_returns_entries_newest_first() {
        let mut copies = HashMap::new();
        copies.insert(
            "default".to_string(),
            Copy {
                entries: vec![
                    entry("https://old.example/", "Old", 5, 1, 10.),
                    entry("https://newest.example/", "Newest", 1, 0, 0.5),
                    entry("https://mid.example/", "Mid", 2, 0, 3.),
                ],
                ..Copy::default()
            },
        );
        let mut history = History { copies };
        let urls: Vec<_> = history
            .recent("default", 2)
            .into_iter()
            .map(|e| e.url)
            .collect();
        assert_eq!(urls, ["https://newest.example/", "https://mid.example/"]);
        assert!(history.recent("other", 5).is_empty());
        assert!(history.recent("default", 0).is_empty());
        let copy = history.copies.get_mut("default").unwrap();
        copy.edit().remove(1);
        assert_eq!(history.recent("default", 1)[0].title, "Mid");
        let copy = history.copies.get_mut("default").unwrap();
        merge(
            copy.edit(),
            vec![entry("https://old.example/", "Updated", 5, 1, 0.)],
        );
        assert_eq!(history.recent("default", 1)[0].title, "Updated");
        assert_eq!(history.recent("default", 100).len(), 2);
    }

    #[test]
    fn top_sites_deduplicates_hosts_and_ranks_by_frecency() {
        let now = now_ms();
        let mut copies = HashMap::new();
        copies.insert(
            "default".to_string(),
            Copy {
                entries: vec![
                    entry(
                        "https://github.com/rust-lang/rust/issues",
                        "Issues",
                        2,
                        0,
                        now - 1_000.,
                    ),
                    entry("https://www.github.com/", "GitHub", 2, 0, now - 1_000.),
                    entry("https://docs.rs/", "Docs.rs", 20, 5, now - 2_000.),
                    entry("https://news.ycombinator.com/", "HN", 1, 0, now - 1_000.),
                ],
                ..Copy::default()
            },
        );
        let history = History { copies };
        let top = history.top_sites("default", 10);
        assert_eq!(top.len(), 3);
        assert_eq!(top[0].url, "https://docs.rs/");
        assert_eq!(top[1].url, "https://www.github.com/");
        assert_eq!(top[2].url, "https://news.ycombinator.com/");
        assert_eq!(history.top_sites("default", 2).len(), 2);
        assert!(history.top_sites("default", 0).is_empty());
        assert!(history.top_sites("missing", 5).is_empty());
    }
}
