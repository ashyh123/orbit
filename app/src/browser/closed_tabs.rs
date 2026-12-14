//! Closed-tab history (Cmd-Shift-T menu and Cmd-Z undo), wired to
//! `orbit_browser_core::closed_tabs` with GPUI favicon cleanup.

use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
};

use gpui::{App, Context, RenderImage, Window};
use gpui_cef::EditCommand;
#[cfg(test)]
pub(super) use orbit_browser_core::closed_tabs::CLOSED_KEPT;
pub(super) use orbit_browser_core::closed_tabs::{
    resolve_clear_unpinned_focus, restore_tab_index, CloseId, ClosedEntry, ClosedTab, ClosedTabs,
    UndoBatchKind,
};

use super::{BrowserWindow, Tab};

/// Maximum number of cleared sidebar Recent URLs kept in memory.
pub(super) const RECENT_CLEARED_URLS_CAP: usize = 256;

/// Evicts an image from every window's sprite atlas once the current effect
/// cycle returns any updating `BrowserWindow` to `App`.
pub(super) fn drop_image_deferred(image: Arc<RenderImage>, cx: &mut App) {
    cx.defer(move |cx| cx.drop_image(image, None));
}

/// FIFO-bounded URL set with O(1) membership lookups.
#[derive(Default)]
pub(super) struct BoundedUrlSet {
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl BoundedUrlSet {
    pub(super) fn insert(&mut self, url: String, cap: usize) {
        if cap == 0 || !self.set.insert(url.clone()) {
            return;
        }
        self.order.push_back(url);
        while self.order.len() > cap {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    pub(super) fn remove(&mut self, url: &str) {
        if self.set.remove(url) {
            if let Some(pos) = self.order.iter().position(|entry| entry == url) {
                self.order.remove(pos);
            }
        }
    }

    pub(super) fn contains(&self, url: &str) -> bool {
        self.set.contains(url)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.set.len()
    }
}

impl BrowserWindow {
    /// What the History menu calls the tabs closed last, most recent first.
    /// A private window says nothing: the menu bar outlives it.
    pub(super) fn recently_closed(&self) -> Vec<String> {
        if self.is_private() || self.is_agent() {
            return Vec::new();
        }
        self.closed_history
            .entries()
            .iter()
            .rev()
            .take(crate::actions::RECENTLY_CLOSED)
            .map(|entry| {
                let name = if entry.title.trim().is_empty() {
                    &entry.url
                } else {
                    &entry.title
                };
                // A menu as wide as a long title pushes off the screen.
                let mut short: String = name.chars().take(60).collect();
                if name.chars().count() > 60 {
                    short.push('…');
                }
                short
            })
            .collect()
    }

    /// Brings back a closed tab, counted from the one closed last.
    pub(super) fn reopen_closed(
        &mut self,
        back: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((entry, removed)) = self.closed_history.reopen(back) else {
            return;
        };
        if let Some(removed) = removed {
            if let Some(old) = removed.tab.favicon {
                drop_image_deferred(old, cx);
            }
            self.hold_undo_key(cx);
        }
        self.open_tab(entry.url, window, cx);
        cx.notify();
    }

    pub(super) fn push_closed(&mut self, url: String, title: String) -> CloseId {
        self.sidebar.recent_cleared_urls.remove(&url);
        self.closed_history.record(url, title)
    }

    pub(super) fn drop_closed_batch_favicons(batch: Vec<ClosedTab<Tab>>, cx: &mut App) {
        for closed in batch {
            if let Some(old) = closed.tab.favicon {
                drop_image_deferred(old, cx);
            }
        }
    }

    /// Keeps what one act closed, for Cmd-Z, and takes Cmd-Z from the pages
    /// for it: until the user types into one, where it is theirs to undo
    /// what they wrote.
    pub(super) fn remember_closed(
        &mut self,
        kind: UndoBatchKind,
        tabs: Vec<ClosedTab<Tab>>,
        cx: &mut Context<Self>,
    ) {
        if let Some(evicted) = self.closed_history.remember(kind, tabs) {
            Self::drop_closed_batch_favicons(evicted.tabs, cx);
        }
        self.hold_undo_key(cx);
    }

    /// Takes Cmd-Z from the pages while there is a close to undo, and gives
    /// it back when there is none.
    pub(super) fn hold_undo_key(&self, cx: &mut Context<Self>) {
        let keys: &[String] = if self.closed_history.can_undo() {
            &["secondary-z".to_string()]
        } else {
            &[]
        };
        if let Some(engine) = cx.try_global::<crate::Engine>() {
            engine.0.reserve_until_typing(keys);
        }
    }

    /// Cmd-Z. In one of the browser's own fields, and in a page that has
    /// been typed in since the last close, it undoes what was written.
    /// Otherwise it undoes the last close, as Arc does.
    pub(super) fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.in_a_field(window) && self.closed_history.can_undo() {
            let still_held = cx
                .try_global::<crate::Engine>()
                .is_some_and(|engine| engine.0.reserved_until_typing());
            if still_held {
                self.undo_close(window, cx);
                return;
            }
            // Typed in a page since: those closes are behind the user now.
            let discarded: Vec<Vec<ClosedTab<Tab>>> = self
                .closed_history
                .discard_undo()
                .map(|batch| batch.tabs)
                .collect();
            for tabs in discarded {
                Self::drop_closed_batch_favicons(tabs, cx);
            }
        }
        self.edit(EditCommand::Undo, window, cx);
    }

    /// Puts back what the last close took out, where it was. One tab comes
    /// back showing; the tabs of a Clear come back behind the one showing.
    pub(super) fn undo_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(batch) = self.closed_history.undo() else {
            return;
        };
        let focus_restored = batch.should_focus();
        let mut back = None;
        let mut saved = false;
        for closed in batch.tabs {
            // Its space may have been deleted since.
            let Some(space) = self
                .spaces
                .iter()
                .position(|space| space.id == closed.space)
            else {
                if let Some(old) = closed.tab.favicon {
                    drop_image_deferred(old, cx);
                }
                continue;
            };
            let id = self.next_tab_id();
            let mut tab = Tab { id, ..closed.tab };
            let space = &mut self.spaces[space];
            if tab
                .folder
                .is_some_and(|folder| !space.folders.iter().any(|f| f.id == folder))
            {
                tab.folder = None;
            }
            saved |= tab.pinned || closed.favorite;
            if closed.favorite {
                let at = closed.index.min(space.favorites.len());
                space.favorites.insert(at, tab);
            } else {
                // Pins stay above Today, whatever has moved since.
                let pins = space.tabs.iter().take_while(|tab| tab.pinned).count();
                let at = restore_tab_index(closed.index, tab.pinned, pins, space.tabs.len());
                space.tabs.insert(at, tab);
            }
            back = Some(id);
        }
        self.hold_undo_key(cx);
        if saved {
            self.save_spaces(cx);
        }
        if let (true, Some(id)) = (focus_restored, back) {
            self.activate(id, window, cx);
        }
        cx.notify();
    }
}
