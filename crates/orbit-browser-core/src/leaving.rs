//! Pure state machine for asking pages `beforeunload` before a window or
//! batch of tabs closes.

use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    time::Duration,
};

/// How long a page gets to say whether it has been used before it is asked
/// anyway.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(800);
/// What a page's answer starts with, among its messages.
pub const ANSWER_PREFIX: &str = "orbit-leave:";
/// Whether the user has done anything in the page, or in any frame in it: a
/// frame's activation reaches all the frames above it.
pub const HAS_BEEN_USED: &str =
    "Boolean(navigator.userActivation && navigator.userActivation.hasBeenActive)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Asked whether it has been used, with no answer yet.
    Probing,
    /// Its `beforeunload` is running, or waiting on the user.
    Asked,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LeaveScope {
    #[default]
    Window,
    Subset,
}

/// What the end of a check leaves to do.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub may_go: bool,
    /// Pages still asked, whose own "Leave site?" should go if staying.
    pub still_asked: Vec<u64>,
}

/// One window's pages being asked whether the window may go, parameterized by
/// the webview identity token `K` (e.g. `gpui::EntityId`).
#[derive(Debug)]
pub struct LeavingState<K> {
    /// A check is under way.
    active: bool,
    /// Whether the active check covers the whole window or only a subset.
    scope: LeaveScope,
    /// The `(tab_id, page_key)` pairs started for the active check.
    active_pages: Vec<(u64, K)>,
    /// The pages not done yet.
    tabs: HashMap<u64, Step>,
    /// The user chose to stay on one of them.
    stayed: bool,
    /// Counts the checks, so a timer left from one does not act on the next.
    round: u64,
    /// Monotonic counter bumped by cancel/stop, so a Quit waiting on a `Subset`
    /// check does not start stage 2 if cancelled during the handoff.
    cancel_epoch: u64,
    /// Pages asked by a check that ended before they answered. Their
    /// agreement may still come, and must not close their tab.
    late: HashSet<u64>,
}

impl<K> Default for LeavingState<K> {
    fn default() -> Self {
        Self {
            active: false,
            scope: LeaveScope::default(),
            active_pages: Vec::new(),
            tabs: HashMap::new(),
            stayed: false,
            round: 0,
            cancel_epoch: 0,
            late: HashSet::new(),
        }
    }
}

impl<K: Copy + Eq + Hash> LeavingState<K> {
    pub fn is_running(&self) -> bool {
        self.active
    }

    pub fn scope(&self) -> LeaveScope {
        self.scope
    }

    pub fn round(&self) -> u64 {
        self.round
    }

    pub fn cancel_epoch(&self) -> u64 {
        self.cancel_epoch
    }

    pub fn bump_cancel_epoch(&mut self) {
        self.cancel_epoch += 1;
    }

    pub fn start(&mut self, pages: impl IntoIterator<Item = (u64, K)>, scope: LeaveScope) {
        self.round += 1;
        self.active = true;
        self.scope = scope;
        self.stayed = false;
        self.active_pages = pages.into_iter().collect();
        self.tabs = self
            .active_pages
            .iter()
            .map(|(id, _)| (*id, Step::Probing))
            .collect();
    }

    pub fn already_asked_with(&self, exclude: &HashSet<(u64, K)>) -> HashSet<(u64, K)> {
        let mut already_asked = exclude.clone();
        already_asked.extend(self.active_pages.iter().copied());
        already_asked
    }

    pub fn is_asked(&self, id: u64) -> bool {
        self.tabs.get(&id) == Some(&Step::Asked)
    }

    pub fn asked_ids(&self) -> Vec<u64> {
        self.tabs
            .iter()
            .filter(|(_, step)| **step == Step::Asked)
            .map(|(id, _)| *id)
            .collect()
    }

    /// The page said whether it has been used. Says whether to ask it now.
    pub fn probed(&mut self, id: u64, used: bool) -> bool {
        if self.tabs.get(&id) != Some(&Step::Probing) {
            return false;
        }
        if used {
            self.tabs.insert(id, Step::Asked);
        } else {
            self.tabs.remove(&id);
        }
        used
    }

    /// The pages that did not say in time, which are asked now.
    pub fn probe_timed_out(&mut self) -> Vec<u64> {
        let mut silent: Vec<u64> = self
            .tabs
            .iter_mut()
            .filter(|(_, step)| **step == Step::Probing)
            .map(|(id, step)| {
                *step = Step::Asked;
                *id
            })
            .collect();
        silent.sort_unstable();
        silent
    }

    /// The page agreed to go. Says whether that was an answer to this, and
    /// so not a reason to close its tab.
    pub fn agreed(&mut self, id: u64) -> bool {
        self.tabs.remove(&id).is_some() || self.late.remove(&id)
    }

    /// The user chose to stay on page `id`. Its page will not agree after
    /// all, so it is done.
    pub fn stay(&mut self, id: u64) {
        if self.tabs.remove(&id).is_some() {
            self.stayed = true;
        }
    }

    /// Page `id`'s "Leave site?" was taken away, which is staying: no
    /// agreement will come from it.
    pub fn withdrawn(&mut self, id: u64) {
        self.late.remove(&id);
    }

    /// Gives up the check as if the user had stayed.
    pub fn give_up(&mut self) {
        if self.is_running() {
            self.stayed = true;
        }
    }

    /// Ends the check once its answer is known.
    pub fn finish(&mut self) -> Option<Outcome> {
        if !self.active || (!self.stayed && !self.tabs.is_empty()) {
            return None;
        }
        let may_go = !self.stayed;
        self.active = false;
        self.scope = LeaveScope::default();
        self.active_pages.clear();
        self.stayed = false;
        let mut still_asked: Vec<u64> = self
            .tabs
            .drain()
            .filter(|(_, step)| *step == Step::Asked)
            .map(|(id, _)| id)
            .collect();
        still_asked.sort_unstable();
        self.late.extend(&still_asked);
        Some(Outcome {
            may_go,
            still_asked,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(id: u64) -> (u64, u64) {
        (id, id + 1000)
    }

    fn pages<const N: usize>(ids: [u64; N]) -> [(u64, u64); N] {
        ids.map(page)
    }

    #[test]
    fn a_window_goes_once_every_page_agrees() {
        let mut leaving = LeavingState::default();
        leaving.start(pages([1, 2, 3]), LeaveScope::Window);
        // 1 was never used: nothing to ask it.
        assert!(!leaving.probed(1, false));
        assert!(leaving.probed(2, true));
        assert_eq!(leaving.finish(), None);
        assert_eq!(leaving.probe_timed_out(), [3]);
        assert!(leaving.agreed(2));
        assert_eq!(leaving.finish(), None);
        assert!(leaving.agreed(3));
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: true,
                still_asked: vec![],
            })
        );
        assert!(!leaving.is_running());
    }

    #[test]
    fn staying_on_one_page_keeps_the_window_and_ends_the_check() {
        let mut leaving = LeavingState::default();
        leaving.start(pages([1, 2, 3]), LeaveScope::Window);
        assert!(leaving.probed(1, true));
        assert!(leaving.probed(2, true));
        assert!(!leaving.probed(3, false));
        leaving.stay(1);
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: false,
                still_asked: vec![2],
            })
        );
        // Page 1 will not agree now, so its own close later is its own.
        assert!(!leaving.agreed(1));
        assert!(!leaving.is_running());
        // Page 2's late agreement answers the check that ended, and must not
        // close its tab; it is heard once.
        assert!(leaving.agreed(2));
        assert!(!leaving.agreed(2));
    }

    #[test]
    fn a_page_whose_prompt_was_taken_away_is_not_waited_for() {
        let mut leaving = LeavingState::default();
        leaving.start(pages([1, 2]), LeaveScope::Window);
        assert!(leaving.probed(1, true));
        assert!(leaving.probed(2, true));
        leaving.stay(1);
        assert_eq!(leaving.finish().map(|o| o.still_asked), Some(vec![2]));
        leaving.withdrawn(2);
        // A close of tab 2 from now on is the user's own, and goes through.
        assert!(!leaving.agreed(2));
    }

    #[test]
    fn staying_on_a_page_outside_the_check_changes_nothing() {
        let mut leaving = LeavingState::default();
        leaving.start(pages([1]), LeaveScope::Window);
        leaving.stay(9);
        assert_eq!(leaving.finish(), None);
        // Nor does a tab's own close, outside any check, count as an answer.
        assert!(!leaving.agreed(9));
    }

    #[test]
    fn a_late_probe_answer_is_ignored() {
        let mut leaving = LeavingState::default();
        leaving.start(pages([1]), LeaveScope::Window);
        assert_eq!(leaving.probe_timed_out(), [1]);
        // Asked already, after the probe ran out of time.
        assert!(!leaving.probed(1, true));
        assert!(leaving.is_asked(1));
    }

    #[test]
    fn giving_up_counts_as_staying() {
        let mut leaving = LeavingState::default();
        // With no check under way there is nothing to give up.
        leaving.give_up();
        assert_eq!(leaving.finish(), None);
        leaving.start(pages([1, 2]), LeaveScope::Window);
        leaving.give_up();
        assert_eq!(leaving.finish().map(|o| o.may_go), Some(false));
    }

    #[test]
    fn a_new_check_starts_a_new_round() {
        let mut leaving = LeavingState::default();
        leaving.start(pages([1]), LeaveScope::Window);
        let first = leaving.round();
        leaving.give_up();
        leaving.finish();
        leaving.start(pages([1]), LeaveScope::Window);
        assert_ne!(leaving.round(), first);
    }

    #[test]
    fn stay_cancels_batch_and_reports_remaining_asked_pages() {
        let mut leaving = LeavingState::default();
        leaving.start(pages([10, 20]), LeaveScope::Subset);
        assert!(leaving.is_running());
        assert_eq!(leaving.scope(), LeaveScope::Subset);
        assert!(leaving.probed(10, true));
        assert!(leaving.probed(20, true));
        leaving.stay(10);
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: false,
                still_asked: vec![20],
            })
        );
        assert!(!leaving.is_running());
        assert_eq!(leaving.scope(), LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());
    }

    #[test]
    fn subset_scope_tracks_active_pages_and_extends_exclusions_by_tab_and_entity() {
        let mut leaving = LeavingState::default();
        let tab_a = (1, 101u64);
        let tab_b = (2, 202u64);
        let tab_a_reloaded = (1, 199u64);

        leaving.start([tab_a], LeaveScope::Subset);
        assert_eq!(leaving.scope(), LeaveScope::Subset);
        assert_eq!(leaving.active_pages, vec![tab_a]);

        let exclude = HashSet::from([tab_b]);
        let already_asked = leaving.already_asked_with(&exclude);
        assert!(already_asked.contains(&tab_a));
        assert!(already_asked.contains(&tab_b));
        // Same tab id with a different webview entity must still be checked.
        assert!(!already_asked.contains(&tab_a_reloaded));
    }

    #[test]
    fn scope_transitions_subset_to_window_and_resets_after_finish() {
        let mut leaving = LeavingState::default();
        assert_eq!(leaving.scope(), LeaveScope::Window);

        let tab_a = page(1);
        let tab_b = page(2);
        leaving.start([tab_a], LeaveScope::Subset);
        assert_eq!(leaving.scope(), LeaveScope::Subset);
        let already_asked = leaving.already_asked_with(&HashSet::new());
        assert_eq!(already_asked, HashSet::from([tab_a]));

        assert!(leaving.probed(tab_a.0, true));
        assert!(leaving.agreed(tab_a.0));
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: true,
                still_asked: vec![],
            })
        );
        assert_eq!(leaving.scope(), LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());

        leaving.start([tab_b], LeaveScope::Window);
        assert_eq!(leaving.scope(), LeaveScope::Window);
        assert_eq!(leaving.active_pages, vec![tab_b]);
        assert!(leaving.probed(tab_b.0, true));
        leaving.stay(tab_b.0);
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: false,
                still_asked: vec![],
            })
        );
        assert_eq!(leaving.scope(), LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());
    }

    #[test]
    fn default_scope_is_window_and_give_up_cancels_subset() {
        let mut leaving = LeavingState::default();
        assert_eq!(leaving.scope(), LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());

        leaving.start(pages([1, 2]), LeaveScope::Subset);
        assert_eq!(leaving.scope(), LeaveScope::Subset);
        assert!(leaving.probed(1, true));
        leaving.give_up();
        assert_eq!(
            leaving.finish(),
            Some(Outcome {
                may_go: false,
                still_asked: vec![1],
            })
        );
        assert!(!leaving.is_running());
        assert_eq!(leaving.scope(), LeaveScope::Window);
        assert!(leaving.active_pages.is_empty());
    }
}
