//! Pure split-view and multi-pane layout state and geometry math.
//!
//! Pixel constants such as `PAGE_GAP` remain in `orbit-browser::style` and are
//! passed in by the UI layer.

use std::{collections::HashMap, time::Duration};

use orbit_core::i18n::t;

/// How long a dragged tab rests on the middle of another's row before it is
/// there to split with it. A tab only passing does nothing to it.
pub const SPLIT_DWELL: Duration = Duration::from_millis(130);
/// The band across the middle of a row that is for joining its tab, as how
/// far into the row the dragged tab has come, from 0 to 1. Short of it the
/// tab is still between the two rows, and past it it takes the row's place.
pub const JOIN_BAND: (f32, f32) = (0.25, 0.7);
/// The same once the row has offered to split: a little wider, so a hand
/// near the band's edge does not flick the offer on and off.
pub const JOINING_BAND: (f32, f32) = (0.15, 0.8);
/// How long a page that is opened by being dropped into a split stays
/// behind its placeholder at least, and at most.
pub const ARRIVE_WAIT: (Duration, Duration) =
    (Duration::from_millis(250), Duration::from_millis(700));
/// How long a page that was open already stays behind the placeholder it is
/// dropped on.
pub const LANDING_WAIT: Duration = Duration::from_millis(120);
/// How long two pages take to slide into a split, or out of one.
pub const SPLIT_MOTION: Duration = Duration::from_millis(220);
/// How long a lone page takes to make room for a tab dragged over it.
pub const MAKE_ROOM: Duration = Duration::from_millis(200);
/// The least of the width either page keeps, however far the gap is dragged.
pub const MIN_SHARE: f32 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// How visible panes are arranged in the page area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayoutKind {
    #[default]
    Single,
    Columns2,
    Columns3,
    MainAndStack,
    Grid2x2,
}

impl LayoutKind {
    pub fn slots(self) -> usize {
        match self {
            Self::Single => 1,
            Self::Columns2 => 2,
            Self::Columns3 => 3,
            Self::MainAndStack => 3,
            Self::Grid2x2 => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Single => t("单栏", "Single"),
            Self::Columns2 => t("双栏", "2 Columns"),
            Self::Columns3 => t("三栏", "3 Columns"),
            Self::MainAndStack => t("主栏 + 堆叠", "Main + Stack"),
            Self::Grid2x2 => t("2×2 网格", "2×2 Grid"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Columns2 => "cols2",
            Self::Columns3 => "cols3",
            Self::MainAndStack => "main_stack",
            Self::Grid2x2 => "grid2x2",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "cols2" => Self::Columns2,
            "cols3" => Self::Columns3,
            "main_stack" => Self::MainAndStack,
            "grid2x2" => Self::Grid2x2,
            _ => Self::Single,
        }
    }
}

/// Two tabs that show together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pair {
    pub left: u64,
    pub right: u64,
    /// How much of the width the left one has, from 0 to 1.
    pub share: f32,
    /// The one whose row in the sidebar the two share, so that changing
    /// sides moves nothing in the sidebar.
    pub host: u64,
}

impl Pair {
    pub fn new(left: u64, right: u64) -> Self {
        Self {
            left,
            right,
            share: 0.5,
            host: left,
        }
    }

    pub fn has(&self, tab: u64) -> bool {
        self.left == tab || self.right == tab
    }

    pub fn side(&self, tab: u64) -> Side {
        if self.left == tab {
            Side::Left
        } else {
            Side::Right
        }
    }

    pub fn at(&self, side: Side) -> u64 {
        match side {
            Side::Left => self.left,
            Side::Right => self.right,
        }
    }

    pub fn other(&self, tab: u64) -> u64 {
        if self.left == tab {
            self.right
        } else {
            self.left
        }
    }

    /// The same two, each where the other was, with the width it had there.
    pub fn swapped(self) -> Self {
        Self {
            left: self.right,
            right: self.left,
            ..self
        }
    }
}

/// How much of a page area `width` wide, starting at `left`, the left page
/// has with the gap's left edge at `gap_left`.
pub fn share_at(gap_left: f32, left: f32, width: f32, page_gap: f32) -> f32 {
    let room = width - page_gap;
    if room <= 0. {
        return 0.5;
    }
    ((gap_left - left) / room).clamp(MIN_SHARE, 1. - MIN_SHARE)
}

/// Which side a tab let go at `x` would take, in a page area `width` wide
/// starting at `left`: the half it is over.
pub fn drop_side(x: f32, left: f32, width: f32) -> Option<Side> {
    if x < left || x > left + width {
        None
    } else if x < left + width / 2. {
        Some(Side::Left)
    } else {
        Some(Side::Right)
    }
}

/// What shows after `dragged` is dropped on `side` of the page, with `active`
/// the tab showing and `showing` its pair if it has one.
pub fn after_drop(showing: Option<Pair>, active: u64, dragged: u64, side: Side) -> Option<Pair> {
    let kept = match showing {
        Some(pair) if pair.has(dragged) => {
            return (pair.side(dragged) != side).then(|| pair.swapped());
        }
        Some(pair) => pair.other(pair.at(side)),
        None if dragged == active => return None,
        None => active,
    };
    let (left, right) = match side {
        Side::Left => (dragged, kept),
        Side::Right => (kept, dragged),
    };
    Some(Pair {
        left,
        right,
        share: showing.map_or(0.5, |pair| pair.share),
        // The row stays where the tab that was already showing has it.
        host: kept,
    })
}

/// What dropping a same-Space tab onto the page area does: either sets a
/// 2-pane `Pair` (1→2 split or 2-pane left/right swap) or auto-adds a pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PageDropAction {
    SplitPair(Pair),
    AddPane(u64),
}

pub fn page_drop_action(
    visible_panes: &[u64],
    showing_pair: Option<Pair>,
    active: u64,
    dragged: u64,
    side: Side,
) -> Option<PageDropAction> {
    if visible_panes.len() <= 1 {
        return after_drop(None, active, dragged, side).map(PageDropAction::SplitPair);
    }
    if visible_panes.len() == 2 && showing_pair.is_some_and(|pair| pair.has(dragged)) {
        return after_drop(showing_pair, active, dragged, side).map(PageDropAction::SplitPair);
    }
    if !visible_panes.contains(&dragged) {
        return Some(PageDropAction::AddPane(dragged));
    }
    None
}

/// What a tab dragged over another's row is there for, by how far in it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowZone {
    Between,
    Join,
    Past,
}

/// `at` is how far down the row the pointer is, from 0 to 1, `from_above`
/// whether the dragged tab's own row lies above this one, and `joining`
/// whether the row has already offered to split.
pub fn row_zone(at: f32, from_above: bool, joining: bool) -> RowZone {
    let depth = if from_above { at } else { 1. - at };
    let (near, far) = if joining { JOINING_BAND } else { JOIN_BAND };
    if depth < near {
        RowZone::Between
    } else if depth > far {
        RowZone::Past
    } else {
        RowZone::Join
    }
}

/// Where a tab was among its space's tabs when a drag picked it up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Origin {
    pub id: u64,
    pub index: usize,
    pub pinned: bool,
    pub folder: Option<u64>,
}

/// Per-Space multi-pane layout state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpaceLayout {
    pub layout: LayoutKind,
    pub extra_panes: Vec<u64>,
}

/// Outcome of removing a tab from a space's split / multi-pane state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovePaneOutcome {
    ExtraPane { fallback: Option<u64> },
    PairMember { survivor: u64, promoted: bool },
    NotInSplit,
}

/// Pure split-pair and per-Space multi-pane layout store.
#[derive(Debug, Clone, Default)]
pub struct SplitState {
    pub pairs: Vec<Pair>,
    pub space_layouts: HashMap<u64, SpaceLayout>,
}

impl SplitState {
    pub fn join(&mut self, left: u64, right: u64) {
        self.put(Pair::new(left, right));
    }

    /// Pairs two tabs, ending whatever pairs they were in.
    pub fn put(&mut self, pair: Pair) {
        self.leave(pair.left);
        self.leave(pair.right);
        self.pairs.push(pair);
    }

    /// Takes `tab` out of its pair, which leaves the other one on its own.
    pub fn leave(&mut self, tab: u64) {
        self.pairs.retain(|pair| !pair.has(tab));
        for state in self.space_layouts.values_mut() {
            state.extra_panes.retain(|id| *id != tab);
        }
    }

    /// Ends the pairs of tabs that are gone.
    pub fn keep_only(&mut self, exists: impl Fn(u64) -> bool) {
        self.pairs
            .retain(|pair| exists(pair.left) && exists(pair.right));
        for state in self.space_layouts.values_mut() {
            state.extra_panes.retain(|id| exists(*id));
        }
    }

    /// Whether `tab` participates in any split pair or multi-pane extra slot.
    pub fn has_tab(&self, tab: u64) -> bool {
        self.pair(tab).is_some()
            || self
                .space_layouts
                .values()
                .any(|state| state.extra_panes.contains(&tab))
    }

    pub fn layout_kind_for(&self, space_id: u64) -> LayoutKind {
        self.space_layouts
            .get(&space_id)
            .map_or(LayoutKind::Single, |state| state.layout)
    }

    pub fn extra_panes_for(&self, space_id: u64) -> &[u64] {
        self.space_layouts
            .get(&space_id)
            .map_or(&[], |state| state.extra_panes.as_slice())
    }

    pub fn restore_layout_for(&mut self, space_id: u64, kind: LayoutKind, extra: Vec<u64>) {
        if kind == LayoutKind::Single && extra.is_empty() {
            self.space_layouts.remove(&space_id);
        } else {
            self.space_layouts.insert(
                space_id,
                SpaceLayout {
                    layout: kind,
                    extra_panes: extra,
                },
            );
        }
    }

    pub fn space_layout_mut(&mut self, space_id: u64) -> &mut SpaceLayout {
        self.space_layouts.entry(space_id).or_default()
    }

    pub fn clear_space_layout(&mut self, space_id: u64) {
        self.space_layouts.remove(&space_id);
    }

    /// Removes `id` from `space_id`'s extra panes or pair, downgrading layout
    /// cleanly (4→3→2→1). `base_before` must be computed BEFORE mutating
    /// `extra_panes`.
    pub fn remove_pane_in_space(
        &mut self,
        space_id: u64,
        id: u64,
        base_before: Option<Pair>,
    ) -> RemovePaneOutcome {
        if self.extra_panes_for(space_id).contains(&id) {
            let (fallback, clear) = {
                let state = self.space_layout_mut(space_id);
                state.extra_panes.retain(|pane| *pane != id);
                state.layout = match state.extra_panes.len() {
                    0 => {
                        if base_before.is_some() {
                            LayoutKind::Columns2
                        } else {
                            LayoutKind::Single
                        }
                    }
                    1 if state.layout == LayoutKind::Grid2x2 => LayoutKind::MainAndStack,
                    _ => state.layout,
                };
                let fallback = base_before
                    .map(|pair| pair.left)
                    .or_else(|| state.extra_panes.first().copied());
                let clear = state.layout == LayoutKind::Single && state.extra_panes.is_empty();
                (fallback, clear)
            };
            if clear {
                self.clear_space_layout(space_id);
            }
            return RemovePaneOutcome::ExtraPane { fallback };
        }
        if let Some(pair) = self.pair(id) {
            let survivor = pair.other(id);
            if !self.extra_panes_for(space_id).is_empty() {
                let promoted = {
                    let state = self.space_layout_mut(space_id);
                    let promoted = state.extra_panes.remove(0);
                    state.layout = match state.extra_panes.len() {
                        0 => LayoutKind::Columns2,
                        1 if state.layout == LayoutKind::Grid2x2 => LayoutKind::MainAndStack,
                        _ => state.layout,
                    };
                    promoted
                };
                let (left, right) = if pair.left == id {
                    (promoted, survivor)
                } else {
                    (survivor, promoted)
                };
                self.put(Pair {
                    left,
                    right,
                    share: pair.share,
                    host: survivor,
                });
                return RemovePaneOutcome::PairMember {
                    survivor,
                    promoted: true,
                };
            }
            self.clear_space_layout(space_id);
            return RemovePaneOutcome::PairMember {
                survivor,
                promoted: false,
            };
        }
        RemovePaneOutcome::NotInSplit
    }

    pub fn pair(&self, tab: u64) -> Option<Pair> {
        self.pairs.iter().copied().find(|pair| pair.has(tab))
    }

    pub fn pairs(&self) -> &[Pair] {
        &self.pairs
    }

    /// Puts back a pair from the last run.
    pub fn restore(&mut self, pair: Pair) {
        if pair.left != pair.right {
            self.put(Pair {
                share: pair.share.clamp(MIN_SHARE, 1. - MIN_SHARE),
                ..pair
            });
        }
    }

    pub fn partner(&self, tab: u64) -> Option<u64> {
        self.pair(tab).map(|pair| pair.other(tab))
    }

    /// Whether going from `from` to `to` stays within a split or multi-pane group.
    pub fn together(&self, from: Option<u64>, to: u64) -> bool {
        let Some(from) = from else {
            return false;
        };
        if from == to {
            return false;
        }
        if self.partner(from) == Some(to) {
            return true;
        }
        let in_pair = |id: u64| self.pair(id).is_some();
        self.space_layouts.values().any(|state| {
            if state.layout.slots() < 3 {
                return false;
            }
            let in_extra = |id: u64| state.extra_panes.contains(&id);
            (in_extra(from) && in_extra(to))
                || (in_extra(from) && in_pair(to))
                || (in_pair(from) && in_extra(to))
        })
    }

    /// Whether `from` and `to` belong to the same visible split or multi-pane
    /// group within `space_id`.
    pub fn together_in(
        &self,
        space_id: u64,
        from: Option<u64>,
        to: u64,
        in_space: impl Fn(u64) -> bool,
    ) -> bool {
        let Some(from) = from else {
            return false;
        };
        if from == to || !in_space(from) || !in_space(to) {
            return false;
        }
        if self.partner(from) == Some(to) {
            return true;
        }
        let Some(state) = self.space_layouts.get(&space_id) else {
            return false;
        };
        if state.layout.slots() < 3 {
            return false;
        }
        let in_extra = |id: u64| state.extra_panes.contains(&id) && in_space(id);
        let first_space_pair = || {
            self.pairs
                .iter()
                .copied()
                .find(|pair| in_space(pair.left) && in_space(pair.right))
        };
        if in_extra(to) {
            in_extra(from) || first_space_pair().is_some_and(|pair| pair.has(from))
        } else if let Some(to_pair) = self
            .pair(to)
            .filter(|pair| in_space(pair.left) && in_space(pair.right))
        {
            in_extra(from) && first_space_pair() == Some(to_pair)
        } else {
            false
        }
    }

    /// Whether `tab` is the one of a pair that is in the other's row.
    pub fn is_guest(&self, tab: u64) -> bool {
        self.pair(tab).is_some_and(|pair| pair.host != tab)
    }

    pub fn set_share(&mut self, tab: u64, share: f32) {
        if let Some(pair) = self.pairs.iter_mut().find(|pair| pair.has(tab)) {
            pair.share = share.clamp(MIN_SHARE, 1. - MIN_SHARE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_PAGE_GAP: f32 = 6.;

    #[test]
    fn a_pair_knows_its_halves() {
        let mut splits = SplitState::default();
        splits.join(1, 2);
        assert_eq!(splits.partner(1), Some(2));
        assert_eq!(splits.partner(2), Some(1));
        assert_eq!(splits.partner(3), None);
        let pair = splits.pair(2).unwrap();
        assert_eq!(pair.side(2), Side::Right);
        assert_eq!(pair.side(1), Side::Left);
        assert!(splits.is_guest(2));
        assert!(!splits.is_guest(1));
    }

    #[test]
    fn a_tab_is_in_one_pair_at_a_time() {
        let mut splits = SplitState::default();
        splits.join(1, 2);
        splits.join(2, 3);
        assert_eq!(splits.partner(1), None);
        assert_eq!(splits.partner(2), Some(3));
    }

    #[test]
    fn leaving_a_pair_ends_it_for_both() {
        let mut splits = SplitState::default();
        splits.join(1, 2);
        splits.leave(2);
        assert_eq!(splits.partner(1), None);
    }

    #[test]
    fn moving_within_a_pair_keeps_both_showing() {
        let mut splits = SplitState::default();
        splits.join(1, 2);
        assert!(splits.together(Some(1), 2));
        assert!(splits.together(Some(2), 1));
        assert!(!splits.together(Some(1), 3));
        assert!(!splits.together(None, 2));
    }

    #[test]
    fn the_gap_gives_each_page_its_share_within_limits() {
        let middle = 100. + (1000. - TEST_PAGE_GAP) / 2.;
        assert!((share_at(middle, 100., 1000., TEST_PAGE_GAP) - 0.5).abs() < 0.001);
        assert_eq!(share_at(0., 100., 1000., TEST_PAGE_GAP), MIN_SHARE);
        assert_eq!(share_at(5000., 100., 1000., TEST_PAGE_GAP), 1. - MIN_SHARE);
        assert_eq!(share_at(50., 0., 0., TEST_PAGE_GAP), 0.5);
    }

    #[test]
    fn a_tab_takes_the_half_of_the_page_it_is_over() {
        assert_eq!(drop_side(150., 100., 900.), Some(Side::Left));
        assert_eq!(drop_side(950., 100., 900.), Some(Side::Right));
        assert_eq!(drop_side(540., 100., 900.), Some(Side::Left));
        assert_eq!(drop_side(560., 100., 900.), Some(Side::Right));
        assert_eq!(drop_side(50., 100., 900.), None);
        assert_eq!(drop_side(1050., 100., 900.), None);
    }

    #[test]
    fn a_tab_dropped_beside_a_lone_page_splits_with_it() {
        let pair = after_drop(None, 1, 2, Side::Left).unwrap();
        assert_eq!((pair.left, pair.right, pair.host), (2, 1, 1));
        let pair = after_drop(None, 1, 2, Side::Right).unwrap();
        assert_eq!((pair.left, pair.right, pair.host), (1, 2, 1));
        assert_eq!(after_drop(None, 1, 1, Side::Left), None);
    }

    #[test]
    fn a_tab_dropped_on_a_split_takes_that_side_of_it() {
        let showing = Pair {
            share: 0.3,
            ..Pair::new(1, 2)
        };
        let pair = after_drop(Some(showing), 1, 3, Side::Left).unwrap();
        assert_eq!((pair.left, pair.right, pair.host), (3, 2, 2));
        assert_eq!(pair.share, 0.3);
        let pair = after_drop(Some(showing), 1, 3, Side::Right).unwrap();
        assert_eq!((pair.left, pair.right, pair.host), (1, 3, 1));
    }

    #[test]
    fn one_of_a_split_dropped_on_the_other_side_changes_places() {
        let showing = Pair::new(1, 2);
        let pair = after_drop(Some(showing), 1, 2, Side::Left).unwrap();
        assert_eq!((pair.left, pair.right, pair.host), (2, 1, 1));
        assert_eq!(after_drop(Some(showing), 1, 2, Side::Right), None);
    }

    #[test]
    fn a_row_has_room_beside_it_a_middle_to_join_and_a_far_end_to_pass() {
        assert_eq!(row_zone(0.1, true, false), RowZone::Between);
        assert_eq!(row_zone(0.5, true, false), RowZone::Join);
        assert_eq!(row_zone(0.9, true, false), RowZone::Past);
        assert_eq!(row_zone(0.9, false, false), RowZone::Between);
        assert_eq!(row_zone(0.5, false, false), RowZone::Join);
        assert_eq!(row_zone(0.1, false, false), RowZone::Past);
    }

    #[test]
    fn a_row_that_has_offered_to_split_holds_on_a_little_longer() {
        assert_eq!(row_zone(0.2, true, false), RowZone::Between);
        assert_eq!(row_zone(0.2, true, true), RowZone::Join);
        assert_eq!(row_zone(0.75, true, false), RowZone::Past);
        assert_eq!(row_zone(0.75, true, true), RowZone::Join);
    }

    #[test]
    fn layout_kind_round_trips_and_reports_slots() {
        orbit_core::i18n::with_language(orbit_core::i18n::UiLanguage::En, || {
            let cases = [
                (LayoutKind::Single, 1, "Single", "single"),
                (LayoutKind::Columns2, 2, "2 Columns", "cols2"),
                (LayoutKind::Columns3, 3, "3 Columns", "cols3"),
                (LayoutKind::MainAndStack, 3, "Main + Stack", "main_stack"),
                (LayoutKind::Grid2x2, 4, "2×2 Grid", "grid2x2"),
            ];
            for (kind, slots, label, name) in cases {
                assert_eq!(kind.slots(), slots);
                assert_eq!(kind.label(), label);
                assert_eq!(kind.as_str(), name);
                assert_eq!(LayoutKind::parse(name), kind);
            }
            assert_eq!(LayoutKind::parse("unknown"), LayoutKind::Single);
        });
    }

    #[test]
    fn multipane_group_stays_together_and_leaves_cleanly() {
        let mut splits = SplitState::default();
        splits.join(1, 2);
        splits.restore_layout_for(1, LayoutKind::Grid2x2, vec![3, 4]);
        assert!(splits.together(Some(1), 2));
        assert!(splits.together(Some(1), 3));
        assert!(splits.together(Some(3), 1));
        assert!(splits.together(Some(3), 4));
        assert!(!splits.together(Some(1), 5));
        assert!(!splits.together(Some(3), 5));
        assert!(!splits.together(Some(5), 3));
        assert!(!splits.together(Some(5), 1));
        splits.leave(3);
        assert_eq!(splits.extra_panes_for(1), &[4]);
    }

    #[test]
    fn multipane_state_is_isolated_per_space() {
        let mut splits = SplitState::default();
        splits.join(1, 2);
        splits.restore_layout_for(100, LayoutKind::Grid2x2, vec![3, 4]);
        assert_eq!(splits.layout_kind_for(200), LayoutKind::Single);
        assert!(splits.extra_panes_for(200).is_empty());

        splits.join(10, 20);
        splits.restore_layout_for(200, LayoutKind::MainAndStack, vec![30]);
        assert_eq!(splits.layout_kind_for(100), LayoutKind::Grid2x2);
        assert_eq!(splits.extra_panes_for(100), &[3, 4]);
        assert_eq!(splits.layout_kind_for(200), LayoutKind::MainAndStack);
        assert_eq!(splits.extra_panes_for(200), &[30]);

        let in_space_100 = |id: u64| matches!(id, 1..=5);
        let in_space_200 = |id: u64| matches!(id, 10 | 20 | 30);
        assert!(splits.together_in(100, Some(1), 3, in_space_100));
        assert!(!splits.together_in(100, Some(1), 30, in_space_100));
        assert!(!splits.together_in(200, Some(10), 3, in_space_200));
        assert!(splits.together_in(200, Some(10), 30, in_space_200));

        splits.keep_only(|id| id != 3);
        assert_eq!(splits.extra_panes_for(100), &[4]);
        assert_eq!(splits.extra_panes_for(200), &[30]);
    }

    #[test]
    fn together_rejects_unrelated_from_and_secondary_pairs() {
        let mut splits = SplitState::default();
        splits.join(1, 2);
        splits.join(10, 11);
        splits.restore_layout_for(1, LayoutKind::Grid2x2, vec![3, 4]);
        let in_space = |id: u64| matches!(id, 1..=5 | 10 | 11);

        assert!(!splits.together(Some(5), 3));
        assert!(!splits.together(Some(5), 4));
        assert!(!splits.together_in(1, Some(5), 3, in_space));
        assert!(!splits.together_in(1, Some(3), 5, in_space));

        assert!(splits.together_in(1, Some(10), 11, in_space));
        assert!(!splits.together_in(1, Some(10), 3, in_space));
        assert!(!splits.together_in(1, Some(3), 10, in_space));

        assert!(splits.together_in(1, Some(1), 3, in_space));
        assert!(splits.together_in(1, Some(3), 1, in_space));
        assert!(splits.together_in(1, Some(3), 4, in_space));
        assert!(splits.together_in(1, Some(4), 3, in_space));
    }

    #[test]
    fn remove_pane_in_space_downgrades_3_to_2_and_4_to_3_with_fallback() {
        let mut splits = SplitState::default();
        splits.join(1, 2);
        splits.restore_layout_for(100, LayoutKind::MainAndStack, vec![3]);
        splits.join(10, 20);
        splits.restore_layout_for(200, LayoutKind::Grid2x2, vec![30, 40]);

        let base = splits.pair(1);
        assert_eq!(
            splits.remove_pane_in_space(100, 3, base),
            RemovePaneOutcome::ExtraPane { fallback: Some(1) }
        );
        assert_eq!(splits.layout_kind_for(100), LayoutKind::Columns2);
        assert!(splits.extra_panes_for(100).is_empty());
        assert_eq!(splits.pair(1), Some(Pair::new(1, 2)));

        let base_200 = splits.pair(10);
        assert_eq!(
            splits.remove_pane_in_space(200, 30, base_200),
            RemovePaneOutcome::ExtraPane { fallback: Some(10) }
        );
        assert_eq!(splits.layout_kind_for(200), LayoutKind::MainAndStack);
        assert_eq!(splits.extra_panes_for(200), &[40]);

        assert_eq!(
            splits.remove_pane_in_space(200, 10, base_200),
            RemovePaneOutcome::PairMember {
                survivor: 20,
                promoted: true,
            }
        );
        assert_eq!(splits.layout_kind_for(200), LayoutKind::Columns2);
        assert!(splits.extra_panes_for(200).is_empty());
        let promoted_pair = splits.pair(20).unwrap();
        assert_eq!(
            (promoted_pair.left, promoted_pair.right, promoted_pair.host),
            (40, 20, 20)
        );
    }

    #[test]
    fn page_drop_auto_adapts_from_single_to_multipane_and_swaps_pairs() {
        assert_eq!(
            page_drop_action(&[1], None, 1, 2, Side::Right),
            Some(PageDropAction::SplitPair(Pair {
                left: 1,
                right: 2,
                share: 0.5,
                host: 1,
            }))
        );
        assert_eq!(page_drop_action(&[1], None, 1, 1, Side::Left), None);

        let pair = Pair::new(1, 2);
        assert_eq!(
            page_drop_action(&[1, 2], Some(pair), 1, 2, Side::Left),
            Some(PageDropAction::SplitPair(pair.swapped()))
        );
        assert_eq!(
            page_drop_action(&[1, 2], Some(pair), 1, 2, Side::Right),
            None
        );

        assert_eq!(
            page_drop_action(&[1, 2], Some(pair), 1, 3, Side::Right),
            Some(PageDropAction::AddPane(3))
        );
        assert_eq!(
            page_drop_action(&[1, 2, 3], Some(pair), 1, 4, Side::Left),
            Some(PageDropAction::AddPane(4))
        );
        assert_eq!(
            page_drop_action(&[1, 2, 3], Some(pair), 1, 3, Side::Right),
            None
        );
    }
}
