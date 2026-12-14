//! One window's Cmd-Shift-T menu and Cmd-Z history. The menu survives a
//! restart. Undo retains the original tab and its location for this session.
//! A close has its own identity even if several tabs share the same URL.

use std::collections::VecDeque;

pub const CLOSED_KEPT: usize = 100;
pub const UNDO_CLOSED_KEPT: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedEntry {
    pub close_id: CloseId,
    pub url: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoBatchKind {
    CloseTab,
    ClearUnpinned,
}

pub struct ClosedTab<T> {
    pub close_id: CloseId,
    pub tab: T,
    pub space: u64,
    pub favorite: bool,
    pub index: usize,
}

pub struct UndoBatch<T> {
    pub kind: UndoBatchKind,
    pub tabs: Vec<ClosedTab<T>>,
}

impl<T> UndoBatch<T> {
    /// Clearing a group leaves focus alone even if only one tab remains in it.
    pub fn should_focus(&self) -> bool {
        self.kind == UndoBatchKind::CloseTab && self.tabs.len() == 1
    }
}

pub struct ClosedTabs<T> {
    recent: Vec<ClosedEntry>,
    undo: VecDeque<UndoBatch<T>>,
    next_id: u64,
}

impl<T> Default for ClosedTabs<T> {
    fn default() -> Self {
        Self {
            recent: Vec::new(),
            undo: VecDeque::new(),
            next_id: 0,
        }
    }
}

impl<T> ClosedTabs<T> {
    /// Oldest first, in session file order.
    pub fn entries(&self) -> &[ClosedEntry] {
        &self.recent
    }

    /// Closing a space and restoring a session add only menu entries.
    pub fn record(&mut self, url: String, title: String) -> CloseId {
        let close_id = CloseId(self.next_id);
        self.next_id += 1;
        if self.recent.len() == CLOSED_KEPT {
            self.recent.remove(0);
        }
        self.recent.push(ClosedEntry {
            close_id,
            url,
            title,
        });
        close_id
    }

    pub fn restore(&mut self, entries: impl IntoIterator<Item = (String, String)>) {
        self.recent.clear();
        for (url, title) in entries {
            self.record(url, title);
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// The caller releases UI resources held by any evicted tabs.
    pub fn remember(
        &mut self,
        kind: UndoBatchKind,
        tabs: Vec<ClosedTab<T>>,
    ) -> Option<UndoBatch<T>> {
        if tabs.is_empty() {
            return None;
        }
        self.undo.push_back(UndoBatch { kind, tabs });
        if self.undo.len() > UNDO_CLOSED_KEPT {
            self.undo.pop_front()
        } else {
            None
        }
    }

    /// Reopening a menu entry consumes only its own undo payload. Other
    /// members of a Clear keep their order and their original focus policy.
    pub fn reopen(&mut self, back: usize) -> Option<(ClosedEntry, Option<ClosedTab<T>>)> {
        let at = self.recent.len().checked_sub(back.checked_add(1)?)?;
        let entry = self.recent.remove(at);
        let removed = self.undo.iter_mut().find_map(|batch| {
            let pos = batch
                .tabs
                .iter()
                .position(|tab| tab.close_id == entry.close_id)?;
            Some(batch.tabs.remove(pos))
        });
        if removed.is_some() {
            self.undo.retain(|batch| !batch.tabs.is_empty());
        }
        Some((entry, removed))
    }

    /// All members leave the menu together, including tabs whose space
    /// disappeared while the operation was on the undo stack.
    pub fn undo(&mut self) -> Option<UndoBatch<T>> {
        let batch = self.undo.pop_back()?;
        self.recent
            .retain(|entry| !batch.tabs.iter().any(|tab| tab.close_id == entry.close_id));
        Some(batch)
    }

    pub fn discard_undo(&mut self) -> impl Iterator<Item = UndoBatch<T>> + '_ {
        self.undo.drain(..)
    }
}

/// Keep pinned tabs above Today even if the user reordered tabs since closing.
pub fn restore_tab_index(index: usize, pinned: bool, pins: usize, len: usize) -> usize {
    if pinned {
        index.min(pins)
    } else {
        index.clamp(pins, len)
    }
}

pub fn resolve_clear_unpinned_focus(
    origin_active: Option<u64>,
    remaining_ids: &[u64],
) -> Option<u64> {
    if let Some(origin) = origin_active {
        if remaining_ids.contains(&origin) {
            return Some(origin);
        }
    }
    remaining_ids.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(history: &mut ClosedTabs<u64>, id: u64) -> ClosedTab<u64> {
        ClosedTab {
            close_id: history.record("https://example.test/".into(), id.to_string()),
            tab: id,
            space: 1,
            favorite: false,
            index: 0,
        }
    }

    fn close(history: &mut ClosedTabs<u64>, id: u64) -> Option<UndoBatch<u64>> {
        let tab = record(history, id);
        history.remember(UndoBatchKind::CloseTab, vec![tab])
    }

    #[test]
    fn cap_closed_retains_most_recent_entries() {
        let mut history = ClosedTabs::default();
        for i in 0..120 {
            close(&mut history, i);
        }
        assert_eq!(history.entries().len(), CLOSED_KEPT);
        assert_eq!(history.entries()[0].title, "20");
        assert_eq!(history.entries().last().unwrap().title, "119");
        assert!(history.reopen(usize::MAX).is_none());
        assert!(history.reopen(CLOSED_KEPT - 1).unwrap().1.is_none());
    }

    #[test]
    fn reopen_closed_strips_matching_undo_entry_so_undo_does_not_duplicate() {
        let mut history = ClosedTabs::default();
        close(&mut history, 1);
        assert_eq!(history.reopen(0).unwrap().1.unwrap().tab, 1);
        assert!(!history.can_undo());
        assert!(history.undo().is_none());
        assert!(history.entries().is_empty());
    }

    #[test]
    fn duplicate_url_close_ids_reopen_newest_and_undo_restores_older() {
        let mut history = ClosedTabs::default();
        close(&mut history, 10);
        close(&mut history, 11);
        let (entry, removed) = history.reopen(0).unwrap();
        assert_eq!(entry.title, "11");
        assert_eq!(removed.unwrap().tab, 11);
        let batch = history.undo().unwrap();
        assert_eq!(batch.tabs.len(), 1);
        assert_eq!(batch.tabs[0].tab, 10);
        assert!(history.entries().is_empty());
        assert!(!history.can_undo());
    }

    #[test]
    fn clear_batch_reopen_one_leaves_only_remaining_for_undo() {
        let mut history = ClosedTabs::default();
        let tabs = vec![record(&mut history, 20), record(&mut history, 21)];
        history.remember(UndoBatchKind::ClearUnpinned, tabs);
        assert_eq!(history.reopen(0).unwrap().1.unwrap().tab, 21);
        let batch = history.undo().unwrap();
        assert_eq!(batch.tabs.len(), 1);
        assert_eq!(batch.tabs[0].tab, 20);
        assert!(!batch.should_focus());
        assert!(history.entries().is_empty());
    }

    #[test]
    fn undo_close_focus_policy_distinguishes_clear_from_single_close() {
        for kind in [UndoBatchKind::CloseTab, UndoBatchKind::ClearUnpinned] {
            for count in [1, 2] {
                let mut history = ClosedTabs::default();
                let tabs = (0..count).map(|id| record(&mut history, id)).collect();
                history.remember(kind, tabs);
                assert_eq!(
                    history.undo().unwrap().should_focus(),
                    kind == UndoBatchKind::CloseTab && count == 1
                );
            }
        }
    }

    #[test]
    fn expiring_or_discarding_undo_keeps_the_menu_and_returns_payloads() {
        let mut history = ClosedTabs::default();
        for i in 0..30 {
            assert!(close(&mut history, i).is_none());
        }
        assert_eq!(close(&mut history, 30).unwrap().tabs[0].tab, 0);
        assert_eq!(history.discard_undo().count(), 30);
        assert!(!history.can_undo());
        assert_eq!(history.entries().len(), 31);
        let (entry, removed) = history.reopen(1).unwrap();
        assert_eq!(entry.title, "29");
        assert!(removed.is_none());
    }

    #[test]
    fn restored_menu_entries_do_not_consume_undo_for_the_same_url() {
        let mut history = ClosedTabs::default();
        history.restore([("https://example.test/".into(), "saved".into())]);
        close(&mut history, 1);
        let (entry, removed) = history.reopen(1).unwrap();
        assert_eq!(entry.title, "saved");
        assert!(removed.is_none());
        assert_eq!(history.undo().unwrap().tabs[0].tab, 1);
    }

    #[test]
    fn restoration_stays_on_the_correct_side_of_the_pins() {
        assert_eq!(restore_tab_index(5, true, 2, 4), 2);
        assert_eq!(restore_tab_index(1, false, 2, 4), 2);
        assert_eq!(restore_tab_index(6, false, 2, 4), 4);
    }

    #[test]
    fn resolve_clear_unpinned_focus_restores_origin_or_falls_back() {
        assert_eq!(resolve_clear_unpinned_focus(Some(2), &[1, 2, 3]), Some(2));
        assert_eq!(resolve_clear_unpinned_focus(Some(5), &[5]), Some(5));
        assert_eq!(resolve_clear_unpinned_focus(Some(9), &[10, 11]), Some(10));
        assert_eq!(resolve_clear_unpinned_focus(None, &[10, 11]), Some(10));
        assert_eq!(resolve_clear_unpinned_focus(None, &[]), None);
    }
}
