//! Per-document element identity and view-specific snapshot history.
//! Callers own the tab lock. Build a fresh table outside it and merge
//! under the lock so concurrent captures of other views retain their refs.

use std::collections::HashMap;

use super::{Options, Scope, Snapshot};

/// Target backing a snapshot ref: either a fast in-process renderer node or a
/// fallback CDP backend DOM node.
#[derive(Clone)]
pub enum RefTarget {
    Renderer {
        frame_id: String,
        node_id: u32,
        frame_offset: (f64, f64),
    },
    Cdp {
        node: i64,
        child_session: Option<String>,
    },
}

/// Stored metadata for one snapshot ref.
#[derive(Clone)]
pub struct RefEntry {
    pub called: String,
    pub target: RefTarget,
}

/// All parameters that can change the rendered view of a document.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SnapshotCacheKey {
    pub options: Options,
    pub scope: Scope,
    pub selector: Option<String>,
    pub root: Option<String>,
}

/// Bound on remembered per-view snapshot texts for `diff: true`.
const MAX_SNAPSHOT_VIEWS: usize = 16;

/// The refs an agent has seen in its snapshots of a tab's current document.
///
/// Snapshots of the same document accumulate: a scoped (selector, subtree or
/// viewport) snapshot refreshes the refs it saw and keeps the others, so a ref
/// stays usable until its element leaves the page (the action then answers
/// `stale_ref`) or the tab moves to a new document (the table resets).
pub struct TabRefs {
    /// The document they are into (`Page::document`).
    document: String,
    /// Each ref's target and human-readable label.
    nodes: HashMap<String, RefEntry>,
    /// Reverse map from backend DOM node ID to ref ID for stable CDP refs across snapshots.
    node_to_ref: HashMap<i64, String>,
    /// Reverse map from renderer `(frame_id, node_id)` to ref ID for stable renderer refs.
    renderer_refs: HashMap<(String, u32), String>,
    /// Next ref number to assign on this document.
    next_ref: usize,
    /// Latest snapshot text per view (`SnapshotCacheKey`), so `diff: true`
    /// compares a view against the same view rather than a differently scoped one.
    last_texts: HashMap<SnapshotCacheKey, String>,
    /// Dirty epoch from `RendererBridge` at the time of the last renderer snapshot.
    cached_epoch: u64,
    /// Cache key for the last renderer snapshot.
    cached_key: Option<SnapshotCacheKey>,
    /// Cached `"<title>\n<url>"` heading for zero-cost cache hits.
    cached_heading: String,
    /// Ref count of the last snapshot, reported again on a cache hit.
    cached_ref_count: usize,
    /// Folded item count of the last snapshot, reported again on a cache hit when > 0.
    cached_folded: usize,
}

pub struct CachedSnapshot<'a> {
    pub heading: &'a str,
    pub text: &'a str,
    pub ref_count: usize,
    pub folded: usize,
}

/// Owned data for the next capture while the tab lock is released.
pub struct PrevSnapshotState {
    pub document: String,
    pub cdp_map: HashMap<i64, String>,
    pub renderer_map: HashMap<(String, u32), String>,
    pub next_ref: usize,
    /// Text of the previous snapshot of the same view, if any.
    pub last_text: Option<String>,
}

impl TabRefs {
    pub fn lookup(&self, name: &str) -> Option<(&str, &RefEntry)> {
        Some((&self.document, self.nodes.get(name)?))
    }

    /// Copy previous text only when a diff was requested.
    pub fn previous(&self, diff_view: Option<&SnapshotCacheKey>) -> PrevSnapshotState {
        PrevSnapshotState {
            document: self.document.clone(),
            cdp_map: self.node_to_ref.clone(),
            renderer_map: self.renderer_refs.clone(),
            next_ref: self.next_ref,
            last_text: diff_view
                .and_then(|view| self.last_texts.get(view))
                .cloned(),
        }
    }

    pub fn cached(&self, epoch: u64, view: &SnapshotCacheKey) -> Option<CachedSnapshot<'_>> {
        if epoch == 0 || self.cached_epoch != epoch || self.cached_key.as_ref() != Some(view) {
            return None;
        }
        Some(CachedSnapshot {
            heading: &self.cached_heading,
            text: self.last_texts.get(view)?,
            ref_count: self.cached_ref_count,
            folded: self.cached_folded,
        })
    }

    pub fn from_snapshot(
        document: String,
        heading: String,
        snapshot: Snapshot,
        next_ref: usize,
        previous: Option<PrevSnapshotState>,
        view: SnapshotCacheKey,
        epoch: u64,
    ) -> Self {
        let (cdp, renderer) = previous
            .map(|prev| (prev.cdp_map, prev.renderer_map))
            .unwrap_or_default();
        let SnapshotRefTables {
            nodes,
            node_to_ref,
            renderer_refs,
        } = build_snapshot_ref_tables(&snapshot.refs, cdp, renderer);
        Self {
            document,
            nodes,
            node_to_ref,
            renderer_refs,
            next_ref,
            last_texts: HashMap::from([(view.clone(), snapshot.text)]),
            cached_epoch: epoch,
            cached_key: (epoch > 0).then_some(view),
            cached_heading: heading,
            cached_ref_count: snapshot.refs.len(),
            cached_folded: snapshot.folded,
        }
    }
}

struct SnapshotRefTables {
    nodes: HashMap<String, RefEntry>,
    node_to_ref: HashMap<i64, String>,
    renderer_refs: HashMap<(String, u32), String>,
}

fn build_snapshot_ref_tables(
    refs: &[super::Ref],
    mut node_to_ref: HashMap<i64, String>,
    mut renderer_refs: HashMap<(String, u32), String>,
) -> SnapshotRefTables {
    let nodes: HashMap<String, RefEntry> = refs
        .iter()
        .map(|found| {
            let called = if found.name.is_empty() {
                format!("the {} {}", found.role, found.id)
            } else {
                format!("the {} \"{}\"", found.role, found.name)
            };
            let target = if let Some((ref frame_id, node_id)) = found.renderer_ref {
                renderer_refs.insert((frame_id.clone(), node_id), found.id.clone());
                RefTarget::Renderer {
                    frame_id: frame_id.clone(),
                    node_id,
                    frame_offset: found.frame_offset,
                }
            } else {
                node_to_ref.insert(found.node, found.id.clone());
                RefTarget::Cdp {
                    node: found.node,
                    child_session: found.session_id.clone(),
                }
            };
            (found.id.clone(), RefEntry { called, target })
        })
        .collect();
    SnapshotRefTables {
        nodes,
        node_to_ref,
        renderer_refs,
    }
}

/// Folds a fresh snapshot's table into the tab's previous one.
///
/// On the same document the previous refs and per-view texts are kept and the
/// fresh snapshot's entries win; on a different document (navigation, reload)
/// the fresh table replaces everything.
pub fn merge_tab_refs(prev: Option<TabRefs>, mut fresh: TabRefs) -> TabRefs {
    let Some(prev) = prev.filter(|prev| prev.document == fresh.document) else {
        return fresh;
    };
    let mut nodes = prev.nodes;
    nodes.extend(fresh.nodes);
    fresh.nodes = nodes;
    let mut node_to_ref = prev.node_to_ref;
    node_to_ref.extend(fresh.node_to_ref);
    fresh.node_to_ref = node_to_ref;
    let mut renderer_refs = prev.renderer_refs;
    renderer_refs.extend(fresh.renderer_refs);
    fresh.renderer_refs = renderer_refs;
    fresh.next_ref = fresh.next_ref.max(prev.next_ref);
    let mut last_texts = prev.last_texts;
    if last_texts.len() >= MAX_SNAPSHOT_VIEWS {
        last_texts.clear();
    }
    last_texts.extend(fresh.last_texts);
    fresh.last_texts = last_texts;
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab_refs(
        document: &str,
        view: SnapshotCacheKey,
        text: &str,
        refs: &[(&str, u32, &str)],
    ) -> TabRefs {
        let mut nodes = HashMap::new();
        let mut renderer_refs = HashMap::new();
        for &(id, node_id, called) in refs {
            nodes.insert(
                id.to_string(),
                RefEntry {
                    called: called.to_string(),
                    target: RefTarget::Renderer {
                        frame_id: "main".to_string(),
                        node_id,
                        frame_offset: (0.0, 0.0),
                    },
                },
            );
            renderer_refs.insert(("main".to_string(), node_id), id.to_string());
        }
        TabRefs {
            document: document.to_string(),
            nodes,
            node_to_ref: HashMap::new(),
            renderer_refs,
            next_ref: refs.len() + 1,
            last_texts: HashMap::from([(view, text.to_string())]),
            cached_epoch: 0,
            cached_key: None,
            cached_heading: String::new(),
            cached_ref_count: refs.len(),
            cached_folded: 0,
        }
    }

    fn full_view() -> SnapshotCacheKey {
        SnapshotCacheKey {
            options: Options::default(),
            scope: Scope::Full,
            selector: None,
            root: None,
        }
    }

    fn header_view() -> SnapshotCacheKey {
        SnapshotCacheKey {
            scope: Scope::Viewport,
            selector: Some(".vector-header-end".to_string()),
            ..full_view()
        }
    }

    #[test]
    fn scoped_snapshot_keeps_refs_from_earlier_snapshot_of_same_document() {
        let full = tab_refs(
            "doc1",
            full_view(),
            "full text",
            &[
                ("e1", 1, "the link \"Home\""),
                ("e40", 40, "the link \"C\""),
            ],
        );
        let mut scoped = tab_refs(
            "doc1",
            header_view(),
            "header text",
            &[
                ("e1", 1, "the link \"Main page\""),
                ("e3", 3, "the button \"Search\""),
            ],
        );
        scoped.next_ref = 4;
        let merged = merge_tab_refs(Some(full), scoped);

        let mut ids: Vec<&str> = merged.nodes.keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["e1", "e3", "e40"]);
        assert_eq!(merged.nodes["e1"].called, "the link \"Main page\"");
        assert_eq!(
            merged
                .renderer_refs
                .get(&("main".to_string(), 40))
                .map(String::as_str),
            Some("e40")
        );
        assert_eq!(merged.next_ref, 4);
        // The response counts only what this snapshot saw.
        assert_eq!(merged.cached_ref_count, 2);
        // `diff: true` on each view compares with that same view.
        assert_eq!(merged.last_texts[&full_view()], "full text");
        assert_eq!(merged.last_texts[&header_view()], "header text");
    }

    #[test]
    fn next_ref_keeps_the_highest_number_seen() {
        let mut full = tab_refs("doc1", full_view(), "a", &[("e1", 1, "x")]);
        full.next_ref = 41;
        let scoped = tab_refs("doc1", header_view(), "b", &[("e3", 3, "y")]);
        assert_eq!(merge_tab_refs(Some(full), scoped).next_ref, 41);
    }

    #[test]
    fn snapshot_of_new_document_resets_the_ref_table() {
        let old = tab_refs("doc1", full_view(), "old", &[("e40", 40, "the link")]);
        let fresh = tab_refs("doc2", full_view(), "new", &[("e1", 1, "the button")]);
        let merged = merge_tab_refs(Some(old), fresh);
        assert!(!merged.nodes.contains_key("e40"));
        assert!(merged.nodes.contains_key("e1"));
        assert!(!merged.renderer_refs.contains_key(&("main".to_string(), 40)));
        assert_eq!(merged.next_ref, 2);
        assert_eq!(merged.last_texts.len(), 1);
        assert_eq!(merged.last_texts[&full_view()], "new");
    }

    #[test]
    fn first_snapshot_is_taken_as_is() {
        let fresh = tab_refs("doc1", full_view(), "t", &[("e1", 1, "x")]);
        let merged = merge_tab_refs(None, fresh);
        assert_eq!(merged.nodes.len(), 1);
    }

    #[test]
    fn remembered_view_texts_stay_bounded() {
        let mut prev = tab_refs("doc1", full_view(), "t", &[]);
        for i in 0..MAX_SNAPSHOT_VIEWS {
            prev.last_texts.insert(
                SnapshotCacheKey {
                    scope: Scope::Subtree,
                    selector: Some(format!("#s{i}")),
                    ..full_view()
                },
                String::new(),
            );
        }
        let fresh = tab_refs("doc1", header_view(), "h", &[]);
        let merged = merge_tab_refs(Some(prev), fresh);
        assert!(merged.last_texts.len() <= MAX_SNAPSHOT_VIEWS);
        assert_eq!(merged.last_texts[&header_view()], "h");
    }

    #[test]
    fn cached_text_requires_the_same_view_and_nonzero_epoch() {
        let mut state = tab_refs("doc1", full_view(), "full", &[]);
        assert!(state.cached(0, &full_view()).is_none());
        state.cached_epoch = 3;
        state.cached_key = Some(full_view());
        assert_eq!(state.cached(3, &full_view()).unwrap().text, "full");
        assert!(state.cached(4, &full_view()).is_none());
        assert!(state.cached(3, &header_view()).is_none());
        let mut shorter = full_view();
        shorter.options.max_bytes = 1024;
        assert!(state.cached(3, &shorter).is_none());
    }

    #[test]
    fn a_capture_preserves_both_kinds_of_targets_and_separates_diff_views() {
        let snapshot = Snapshot {
            text: "page".into(),
            refs: vec![
                crate::snapshot::Ref {
                    id: "e1".into(),
                    node: 7,
                    role: "link".into(),
                    name: "Home".into(),
                    session_id: Some("child".into()),
                    renderer_ref: None,
                    frame_offset: (0., 0.),
                },
                crate::snapshot::Ref {
                    id: "e2".into(),
                    node: 0,
                    role: "button".into(),
                    name: String::new(),
                    session_id: None,
                    renderer_ref: Some(("sub".into(), 42)),
                    frame_offset: (3., 8.),
                },
            ],
            folded: 1,
            left_out: 0,
        };
        let state = TabRefs::from_snapshot(
            "doc1".into(),
            "title".into(),
            snapshot,
            3,
            None,
            full_view(),
            7,
        );
        let (document, entry) = state.lookup("e1").unwrap();
        assert_eq!(document, "doc1");
        assert_eq!(entry.called, "the link \"Home\"");
        assert!(
            matches!(&entry.target, RefTarget::Cdp {node: 7, child_session: Some(id)} if id == "child")
        );
        let (_, entry) = state.lookup("e2").unwrap();
        assert_eq!(entry.called, "the button e2");
        assert!(
            matches!(&entry.target, RefTarget::Renderer {frame_id, node_id: 42, frame_offset} if frame_id == "sub" && *frame_offset == (3., 8.))
        );
        let prev = state.previous(Some(&full_view()));
        assert_eq!(prev.last_text.as_deref(), Some("page"));
        assert_eq!(prev.cdp_map[&7], "e1");
        assert_eq!(prev.renderer_map[&("sub".into(), 42)], "e2");
        assert!(state.previous(Some(&header_view())).last_text.is_none());
        assert!(state.previous(None).last_text.is_none());
        assert_eq!(state.cached(7, &full_view()).unwrap().folded, 1);
    }
}
