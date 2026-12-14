//! Pure pinned-tab folder tree logic.
//!
//! `Space.tabs` stays one flat list with pinned tabs first. A folder is a name
//! in `folders` and a `folder` id on the pins in it. Where a folder sits
//! follows from its first pin, so there is no second order to keep in step.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// How much deeper each level of folders is drawn.
pub const FOLDER_INDENT: f32 = 16.;

/// Serialized representation of a folder, decoupled from `app/src/prefs.rs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderDto {
    pub id: u64,
    #[serde(default)]
    pub parent: Option<u64>,
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub id: u64,
    /// The folder it is in. `None` is the top of the pinned tabs.
    pub parent: Option<u64>,
    pub name: String,
    pub collapsed: bool,
}

impl Folder {
    pub fn to_dto(&self) -> FolderDto {
        FolderDto {
            id: self.id,
            parent: self.parent,
            name: self.name.clone(),
            collapsed: self.collapsed,
        }
    }
}

/// A pinned tab, as far as the tree cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin {
    pub id: u64,
    pub folder: Option<u64>,
}

/// Somewhere to put a pin or a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The end of a folder.
    Into(u64),
    /// Just before a pin, in whichever folder that pin is.
    Before(u64),
    /// The top of the pinned tabs, outside every folder.
    Start,
    /// The bottom of the pinned tabs, outside every folder.
    End,
}

/// A line in the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Folder { id: u64, depth: usize },
    Pin { id: u64, depth: usize },
}

/// A space's pins and folders. `pins` is in sidebar order once settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree {
    pub pins: Vec<Pin>,
    pub folders: Vec<Folder>,
}

impl Tree {
    pub fn new(pins: Vec<Pin>, folders: Vec<Folder>) -> Self {
        let mut tree = Self { pins, folders };
        tree.settle();
        tree
    }

    pub fn folder(&self, id: u64) -> Option<&Folder> {
        self.folders.iter().find(|folder| folder.id == id)
    }

    fn parent_of(&self, id: u64) -> Option<u64> {
        self.folder(id).and_then(|folder| folder.parent)
    }

    /// `folder` and every folder around it, innermost first.
    pub fn chain(&self, folder: Option<u64>) -> Vec<u64> {
        std::iter::successors(folder, |id| self.parent_of(*id)).collect()
    }

    fn is_inside(&self, folder: Option<u64>, ancestor: u64) -> bool {
        self.chain(folder).contains(&ancestor)
    }

    /// Makes sense of folders and pins that point at nothing, or a folder
    /// inside itself, by moving them to the top level. A damaged file costs
    /// the nesting, never a tab.
    fn heal(&mut self) {
        for index in 0..self.folders.len() {
            let id = self.folders[index].id;
            let mut above = self.folders[index].parent;
            for _ in 0..=self.folders.len() {
                let Some(parent) = above else { break };
                if parent == id || self.folder(parent).is_none() {
                    self.folders[index].parent = None;
                    break;
                }
                above = self.parent_of(parent);
            }
            if above.is_some() {
                self.folders[index].parent = None;
            }
        }
        for index in 0..self.pins.len() {
            if self.pins[index]
                .folder
                .is_some_and(|folder| self.folder(folder).is_none())
            {
                self.pins[index].folder = None;
            }
        }
    }

    /// Lists a level of the tree, depth first, each row with whether a
    /// collapsed folder hides it.
    fn walk(&self, parent: Option<u64>, depth: usize, hidden: bool, rows: &mut Vec<(Row, bool)>) {
        let mut seen = Vec::new();
        for pin in &self.pins {
            if pin.folder == parent {
                rows.push((Row::Pin { id: pin.id, depth }, hidden));
                continue;
            }
            // Nested here, through whichever folder of this level leads to it.
            let chain = self.chain(pin.folder);
            let child = chain
                .iter()
                .copied()
                .find(|id| self.parent_of(*id) == parent);
            if let Some(child) = child.filter(|child| !seen.contains(child)) {
                seen.push(child);
                self.walk_folder(child, depth, hidden, rows);
            }
        }
        for folder in &self.folders {
            if folder.parent == parent && !seen.contains(&folder.id) {
                self.walk_folder(folder.id, depth, hidden, rows);
            }
        }
    }

    fn walk_folder(&self, id: u64, depth: usize, hidden: bool, rows: &mut Vec<(Row, bool)>) {
        let collapsed = self.folder(id).is_some_and(|folder| folder.collapsed);
        rows.push((Row::Folder { id, depth }, hidden));
        self.walk(Some(id), depth + 1, hidden || collapsed, rows);
    }

    /// Puts `pins` in sidebar order, after anything that may have upset it.
    pub fn settle(&mut self) {
        self.heal();
        let mut rows = Vec::new();
        self.walk(None, 0, false, &mut rows);
        let rank: HashMap<u64, usize> = rows
            .iter()
            .filter_map(|(row, _)| match row {
                Row::Pin { id, .. } => Some(*id),
                Row::Folder { .. } => None,
            })
            .enumerate()
            .map(|(rank, id)| (id, rank))
            .collect();
        self.pins.sort_by_key(|pin| rank.get(&pin.id).copied());
    }

    /// The rows the sidebar shows. A pin `keep` picks stays in sight inside a
    /// collapsed folder, and so do the folders around it. With the whole
    /// pinned section `folded`, only those pins show, without their folders.
    pub fn rows(&self, keep: impl Fn(u64) -> bool, folded: bool) -> Vec<Row> {
        if folded {
            let kept = self.pins.iter().filter(|pin| keep(pin.id));
            return kept
                .map(|pin| Row::Pin {
                    id: pin.id,
                    depth: 0,
                })
                .collect();
        }
        let open: Vec<u64> = self
            .pins
            .iter()
            .filter(|pin| keep(pin.id))
            .flat_map(|pin| self.chain(pin.folder))
            .collect();
        let mut rows = Vec::new();
        self.walk(None, 0, false, &mut rows);
        rows.into_iter()
            .filter(|(row, hidden)| {
                !hidden
                    || match row {
                        Row::Pin { id, .. } => keep(*id),
                        Row::Folder { id, .. } => open.contains(id),
                    }
            })
            .map(|(row, _)| row)
            .collect()
    }

    /// The pins showing, in sidebar order: what Cmd-1 through Cmd-9 count.
    pub fn flatten(&self, keep: impl Fn(u64) -> bool, folded: bool) -> Vec<u64> {
        let rows = self.rows(keep, folded);
        rows.into_iter()
            .filter_map(|row| match row {
                Row::Pin { id, .. } => Some(id),
                Row::Folder { .. } => None,
            })
            .collect()
    }

    /// Adds a folder. `around` puts a pin in it, the folder taking the place
    /// the pin had.
    pub fn insert_folder(&mut self, mut folder: Folder, around: Option<u64>) {
        if let Some(pin) = self.pins.iter_mut().find(|pin| Some(pin.id) == around) {
            folder.parent = pin.folder;
            pin.folder = Some(folder.id);
        }
        self.folders.push(folder);
        self.settle();
    }

    /// Takes a folder away. What was in it stays, one level up.
    pub fn remove_folder(&mut self, id: u64) {
        let Some(index) = self.folders.iter().position(|folder| folder.id == id) else {
            return;
        };
        let parent = self.folders.remove(index).parent;
        for pin in self.pins.iter_mut().filter(|pin| pin.folder == Some(id)) {
            pin.folder = parent;
        }
        for folder in self.folders.iter_mut().filter(|f| f.parent == Some(id)) {
            folder.parent = parent;
        }
        self.settle();
    }

    pub fn move_pin(&mut self, id: u64, place: Place) {
        if place == Place::Before(id) {
            return;
        }
        let Some(from) = self.pins.iter().position(|pin| pin.id == id) else {
            return;
        };
        let mut pin = self.pins.remove(from);
        let to = match place {
            // Last of all: settling gathers it into the folder, at its end.
            Place::Into(folder) => {
                pin.folder = Some(folder);
                self.pins.len()
            }
            Place::Before(target) => match self.pins.iter().position(|pin| pin.id == target) {
                Some(index) => {
                    pin.folder = self.pins[index].folder;
                    index
                }
                None => from.min(self.pins.len()),
            },
            Place::Start => {
                pin.folder = None;
                0
            }
            Place::End => {
                pin.folder = None;
                self.pins.len()
            }
        };
        self.pins.insert(to, pin);
        self.settle();
    }

    /// Moves a folder and everything in it. Says no to a place inside itself.
    pub fn move_folder(&mut self, id: u64, place: Place) -> bool {
        let target = |target: u64| self.pins.iter().find(|pin| pin.id == target);
        let parent = match place {
            Place::Into(folder) => Some(folder),
            Place::Before(pin) => match target(pin) {
                Some(pin) => pin.folder,
                None => return false,
            },
            Place::Start | Place::End => None,
        };
        if self.folder(id).is_none() || self.is_inside(parent, id) {
            return false;
        }
        let (block, mut rest): (Vec<Pin>, Vec<Pin>) = self
            .pins
            .iter()
            .partition(|pin| self.is_inside(pin.folder, id));
        let to = match place {
            Place::Before(pin) => rest
                .iter()
                .position(|other| other.id == pin)
                .unwrap_or(rest.len()),
            Place::Start => 0,
            Place::Into(_) | Place::End => rest.len(),
        };
        rest.splice(to..to, block);
        self.pins = rest;
        if let Some(folder) = self.folders.iter_mut().find(|folder| folder.id == id) {
            folder.parent = parent;
        }
        self.settle();
        true
    }
}

/// Converts serialized folder DTOs into runtime [`Folder`] entries.
pub fn saved_folders(saved: &[FolderDto]) -> Vec<Folder> {
    saved
        .iter()
        .map(|folder| Folder {
            id: folder.id,
            parent: folder.parent,
            name: folder.name.clone(),
            collapsed: folder.collapsed,
        })
        .collect()
}

/// Brings a file's folders into `here`, and says which folder each of the
/// file's ids became. One already here, by id or by name under the same
/// parent, is used as it is. A folder whose parent never turns up, as in a
/// damaged file, goes at the top.
pub fn merge_folders(
    here: &mut Vec<Folder>,
    saved: &[FolderDto],
    mut new_id: impl FnMut() -> u64,
) -> HashMap<u64, u64> {
    let mut merged = HashMap::new();
    let mut waiting: Vec<&FolderDto> = saved.iter().collect();
    while !waiting.is_empty() {
        let (ready, later): (Vec<_>, Vec<_>) = waiting.iter().copied().partition(|folder| {
            folder
                .parent
                .is_none_or(|parent| merged.contains_key(&parent))
        });
        // Nothing can move on, so what is left has no parent to wait for.
        let stuck = ready.is_empty();
        let (ready, later) = if stuck {
            (later, ready)
        } else {
            (ready, later)
        };
        for folder in ready {
            let parent = folder.parent.and_then(|id| merged.get(&id).copied());
            let same = |other: &&Folder| other.name == folder.name;
            let found = here
                .iter()
                .filter(same)
                .find(|other| other.id == folder.id)
                .or_else(|| {
                    here.iter()
                        .filter(same)
                        .find(|other| other.parent == parent)
                })
                .map(|other| other.id);
            let id = found.unwrap_or_else(|| {
                let id = new_id();
                here.push(Folder {
                    id,
                    parent,
                    name: folder.name.clone(),
                    collapsed: folder.collapsed,
                });
                id
            });
            merged.insert(folder.id, id);
        }
        waiting = later;
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: u64, parent: Option<u64>) -> Folder {
        Folder {
            id,
            parent,
            name: format!("Folder {id}"),
            collapsed: false,
        }
    }

    fn pin(id: u64, folder: Option<u64>) -> Pin {
        Pin { id, folder }
    }

    /// `1, [10: 2, [11: 3], 4], 5`
    fn sample() -> Tree {
        Tree::new(
            vec![
                pin(1, None),
                pin(2, Some(10)),
                pin(3, Some(11)),
                pin(4, Some(10)),
                pin(5, None),
            ],
            vec![folder(10, None), folder(11, Some(10))],
        )
    }

    fn order(tree: &Tree) -> Vec<u64> {
        tree.pins.iter().map(|pin| pin.id).collect()
    }

    fn shown(tree: &Tree) -> Vec<Row> {
        tree.rows(|_| false, false)
    }

    #[test]
    fn the_rows_nest_and_keep_the_flat_order() {
        let tree = sample();
        assert_eq!(
            shown(&tree),
            [
                Row::Pin { id: 1, depth: 0 },
                Row::Folder { id: 10, depth: 0 },
                Row::Pin { id: 2, depth: 1 },
                Row::Folder { id: 11, depth: 1 },
                Row::Pin { id: 3, depth: 2 },
                Row::Pin { id: 4, depth: 1 },
                Row::Pin { id: 5, depth: 0 },
            ]
        );
        assert_eq!(tree.flatten(|_| false, false), [1, 2, 3, 4, 5]);
        assert_eq!(order(&tree), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_folder_sits_where_its_first_pin_is() {
        let tree = Tree::new(
            vec![pin(1, None), pin(2, Some(10)), pin(3, None)],
            vec![folder(10, None)],
        );
        assert_eq!(
            shown(&tree),
            [
                Row::Pin { id: 1, depth: 0 },
                Row::Folder { id: 10, depth: 0 },
                Row::Pin { id: 2, depth: 1 },
                Row::Pin { id: 3, depth: 0 },
            ]
        );
    }

    #[test]
    fn scattered_pins_are_gathered_into_their_folder() {
        let tree = Tree::new(
            vec![pin(1, Some(10)), pin(2, None), pin(3, Some(10))],
            vec![folder(10, None)],
        );
        assert_eq!(order(&tree), [1, 3, 2]);
    }

    #[test]
    fn an_empty_folder_waits_at_the_end_of_its_parent() {
        let tree = Tree::new(
            vec![pin(1, None), pin(2, Some(10)), pin(3, None)],
            vec![folder(11, None), folder(12, Some(10)), folder(10, None)],
        );
        assert_eq!(
            shown(&tree),
            [
                Row::Pin { id: 1, depth: 0 },
                Row::Folder { id: 10, depth: 0 },
                Row::Pin { id: 2, depth: 1 },
                Row::Folder { id: 12, depth: 1 },
                Row::Pin { id: 3, depth: 0 },
                Row::Folder { id: 11, depth: 0 },
            ]
        );
    }

    #[test]
    fn a_collapsed_folder_hides_everything_inside() {
        let mut tree = sample();
        tree.folders[0].collapsed = true;
        assert_eq!(
            shown(&tree),
            [
                Row::Pin { id: 1, depth: 0 },
                Row::Folder { id: 10, depth: 0 },
                Row::Pin { id: 5, depth: 0 },
            ]
        );
        assert_eq!(tree.flatten(|_| false, false), [1, 5]);
    }

    #[test]
    fn the_tab_showing_stays_in_sight_with_its_folders() {
        let mut tree = sample();
        tree.folders[0].collapsed = true;
        tree.folders[1].collapsed = true;
        assert_eq!(
            tree.rows(|id| id == 3, false),
            [
                Row::Pin { id: 1, depth: 0 },
                Row::Folder { id: 10, depth: 0 },
                Row::Folder { id: 11, depth: 1 },
                Row::Pin { id: 3, depth: 2 },
                Row::Pin { id: 5, depth: 0 },
            ]
        );
        assert_eq!(tree.flatten(|id| id == 3, false), [1, 3, 5]);
    }

    #[test]
    fn a_folded_section_shows_only_the_tab_showing_without_its_folders() {
        let tree = sample();
        assert_eq!(
            tree.rows(|id| id == 3, true),
            [Row::Pin { id: 3, depth: 0 }]
        );
        assert_eq!(tree.flatten(|_| false, true), Vec::<u64>::new());
    }

    #[test]
    fn a_pin_moved_into_a_folder_lands_at_its_end() {
        let mut tree = sample();
        tree.move_pin(5, Place::Into(10));
        assert_eq!(order(&tree), [1, 2, 3, 4, 5]);
        assert_eq!(tree.pins[4], pin(5, Some(10)));
        tree.move_pin(1, Place::Into(11));
        assert_eq!(order(&tree), [2, 3, 1, 4, 5]);
        assert_eq!(tree.pins[2], pin(1, Some(11)));
    }

    #[test]
    fn a_pin_moved_into_an_empty_folder_brings_the_folder_with_it() {
        let mut tree = Tree::new(
            vec![pin(1, None), pin(2, None)],
            vec![folder(10, None), folder(11, None)],
        );
        tree.move_pin(1, Place::Into(11));
        assert_eq!(
            shown(&tree),
            [
                Row::Pin { id: 2, depth: 0 },
                Row::Folder { id: 11, depth: 0 },
                Row::Pin { id: 1, depth: 1 },
                Row::Folder { id: 10, depth: 0 },
            ]
        );
    }

    #[test]
    fn a_pin_can_leave_every_folder() {
        let mut tree = sample();
        tree.move_pin(3, Place::Start);
        assert_eq!(tree.pins[0], pin(3, None));
        tree.move_pin(2, Place::End);
        assert_eq!(tree.pins[4], pin(2, None));
        assert_eq!(order(&tree), [3, 1, 4, 5, 2]);
    }

    #[test]
    fn a_pin_placed_before_another_joins_its_folder() {
        let mut tree = sample();
        tree.move_pin(5, Place::Before(3));
        assert_eq!(order(&tree), [1, 2, 5, 3, 4]);
        assert_eq!(tree.pins[2], pin(5, Some(11)));
    }

    #[test]
    fn a_pin_placed_before_itself_stays_put() {
        let mut tree = sample();
        let before = tree.clone();
        tree.move_pin(3, Place::Before(3));
        tree.move_pin(99, Place::Start);
        assert_eq!(tree, before);
    }

    #[test]
    fn a_folder_moves_with_everything_in_it() {
        let mut tree = sample();
        assert!(tree.move_folder(10, Place::End));
        assert_eq!(order(&tree), [1, 5, 2, 3, 4]);
        assert!(tree.move_folder(10, Place::Before(1)));
        assert_eq!(order(&tree), [2, 3, 4, 1, 5]);
        assert!(tree.move_folder(11, Place::Start));
        assert_eq!(order(&tree), [3, 2, 4, 1, 5]);
        assert_eq!(tree.folders[1].parent, None);
    }

    #[test]
    fn a_folder_cannot_go_inside_itself() {
        let mut tree = sample();
        let before = tree.clone();
        assert!(!tree.move_folder(10, Place::Into(10)));
        assert!(!tree.move_folder(10, Place::Into(11)));
        assert!(!tree.move_folder(10, Place::Before(3)));
        assert_eq!(tree, before);
    }

    #[test]
    fn a_folder_can_nest_in_another() {
        let mut tree = Tree::new(
            vec![pin(1, Some(10)), pin(2, Some(11)), pin(3, None)],
            vec![folder(10, None), folder(11, None)],
        );
        assert!(tree.move_folder(11, Place::Into(10)));
        assert_eq!(
            shown(&tree),
            [
                Row::Folder { id: 10, depth: 0 },
                Row::Pin { id: 1, depth: 1 },
                Row::Folder { id: 11, depth: 1 },
                Row::Pin { id: 2, depth: 2 },
                Row::Pin { id: 3, depth: 0 },
            ]
        );
    }

    #[test]
    fn removing_a_folder_keeps_what_was_in_it() {
        let mut tree = sample();
        tree.remove_folder(10);
        assert_eq!(order(&tree), [1, 2, 3, 4, 5]);
        assert_eq!(tree.pins[1], pin(2, None));
        assert_eq!(tree.pins[2], pin(3, Some(11)));
        assert_eq!(tree.folders[0].parent, None);
    }

    #[test]
    fn a_new_folder_around_a_pin_takes_its_place() {
        let mut tree = sample();
        tree.insert_folder(folder(12, None), Some(3));
        assert_eq!(order(&tree), [1, 2, 3, 4, 5]);
        assert_eq!(tree.pins[2], pin(3, Some(12)));
        assert_eq!(tree.folders[2].parent, Some(11));
    }

    fn saved_folder(id: u64, parent: Option<u64>, name: &str) -> FolderDto {
        FolderDto {
            id,
            parent,
            name: name.into(),
            collapsed: false,
        }
    }

    #[test]
    fn imported_folders_join_those_here_and_keep_their_nesting() {
        let mut here = saved_folders(&[saved_folder(1, None, "Work")]);
        let file = [
            saved_folder(8, Some(7), "Docs"),
            saved_folder(7, None, "Work"),
            saved_folder(9, None, "New"),
        ];
        let mut next = 100;
        let merged = merge_folders(&mut here, &file, || {
            next += 1;
            next
        });
        assert_eq!(merged[&7], 1);
        let docs = here.iter().find(|folder| folder.id == merged[&8]).unwrap();
        assert_eq!(docs.parent, Some(1));
        assert_eq!(here.len(), 3);
    }

    #[test]
    fn a_folder_loop_in_a_file_does_not_hang_the_import() {
        let file = [saved_folder(1, Some(2), "a"), saved_folder(2, Some(1), "b")];
        let mut here = Vec::new();
        let mut next = 0;
        let merged = merge_folders(&mut here, &file, || {
            next += 1;
            next
        });
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn a_damaged_tree_loses_nesting_but_no_pin() {
        let tree = Tree::new(
            vec![pin(1, Some(99)), pin(2, Some(10)), pin(3, Some(12))],
            vec![
                folder(10, Some(11)),
                folder(11, Some(10)),
                folder(12, Some(98)),
            ],
        );
        assert_eq!(tree.pins.len(), 3);
        assert_eq!(tree.pins[0], pin(1, None));
        assert_eq!(tree.folder(12).unwrap().parent, None);
        // The loop is broken wherever it first shows.
        assert!(tree.chain(Some(10)).len() <= 2);
        assert_eq!(tree.flatten(|_| false, false).len(), 3);
    }
}
