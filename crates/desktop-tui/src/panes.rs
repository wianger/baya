//! What the desk's tabs show: each tab a tree of panes ([`crate::layout`]),
//! each pane a leaf naming what it shows. Pure, and it only arranges: a
//! pane opened, closed or restored never starts or stops anything; a leaf
//! whose session or terminal is gone says so where it is.
//!
//! One thing shows in one place: showing a session or terminal already in
//! a pane goes to that pane.

use std::collections::BTreeMap;

use core_schema::ids::{SessionId, TermId};
use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};

use crate::layout::{PaneId, STEP, Split, Toward, Tree};

/// What a pane shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Leaf {
    /// Nothing yet: what is chosen in the sidebar comes here.
    Empty,
    Conversation(SessionId),
    Terminal(TermId),
    /// A session's changes.
    Changes(SessionId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub tree: Tree,
    pub focused: PaneId,
    /// Only the focused pane shows.
    pub zoomed: bool,
}

/// The area focus moves and dividers are judged in: only proportions
/// count, so the screen's own size never changes where focus goes.
const NOMINAL: Rect = Rect {
    x: 0,
    y: 0,
    width: 1200,
    height: 600,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Panes {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub leaves: BTreeMap<PaneId, Leaf>,
    /// The next pane's ID.
    next: u32,
}

impl Default for Panes {
    fn default() -> Self {
        Self {
            tabs: vec![Tab {
                tree: Tree::new(PaneId(1)),
                focused: PaneId(1),
                zoomed: false,
            }],
            active: 0,
            leaves: BTreeMap::from([(PaneId(1), Leaf::Empty)]),
            next: 2,
        }
    }
}

impl Panes {
    #[must_use]
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    #[must_use]
    pub fn focused(&self) -> PaneId {
        self.tab().focused
    }

    /// What the focused pane shows.
    #[must_use]
    pub fn leaf(&self) -> Leaf {
        self.leaves
            .get(&self.focused())
            .copied()
            .unwrap_or(Leaf::Empty)
    }

    /// Where `leaf` shows: its tab and pane.
    #[must_use]
    pub fn find(&self, leaf: Leaf) -> Option<(usize, PaneId)> {
        if leaf == Leaf::Empty {
            return None;
        }
        self.tabs.iter().enumerate().find_map(|(at, tab)| {
            tab.tree
                .panes()
                .into_iter()
                .find(|p| self.leaves.get(p) == Some(&leaf))
                .map(|p| (at, p))
        })
    }

    /// Shows `leaf`: where it already shows, else in the focused pane.
    pub fn show(&mut self, leaf: Leaf) {
        if let Some((tab, pane)) = self.find(leaf) {
            self.active = tab;
            self.focus(pane);
            return;
        }
        let focused = self.focused();
        self.leaves.insert(focused, leaf);
    }

    /// Focuses `pane` of the active tab; a zoomed tab zooms on to it.
    pub fn focus(&mut self, pane: PaneId) {
        let tab = self.tab_mut();
        if tab.tree.contains(pane) {
            tab.focused = pane;
        }
    }

    /// Splits the focused pane: the new, empty one takes the second side
    /// and the focus.
    pub fn split(&mut self, split: Split) -> PaneId {
        let new = PaneId(self.next);
        self.next += 1;
        let tab = &mut self.tabs[self.active];
        tab.tree.split(tab.focused, split, new, 500);
        tab.focused = new;
        tab.zoomed = false;
        self.leaves.insert(new, Leaf::Empty);
        new
    }

    /// Shows `leaf` beside `at`, to its right, with `share` thousandths
    /// left to `at`; the focus stays. The new pane, or `None` when `at` is
    /// not in the active tab.
    pub fn beside(&mut self, at: PaneId, leaf: Leaf, share: u16) -> Option<PaneId> {
        let new = PaneId(self.next);
        let tab = &mut self.tabs[self.active];
        if !tab.tree.split(at, Split::Columns, new, share) {
            return None;
        }
        self.next += 1;
        tab.zoomed = false;
        self.leaves.insert(new, leaf);
        Some(new)
    }

    /// Closes the focused pane; what it showed goes on running. The last
    /// pane of a tab closes the tab, and the last tab's last pane is
    /// emptied instead.
    pub fn close(&mut self) {
        let focused = self.focused();
        let tab = &mut self.tabs[self.active];
        if tab.tree.close(focused) {
            // Its neighbour on the side it was on, else the first.
            tab.focused = tab.tree.panes()[0];
            self.leaves.remove(&focused);
            return;
        }
        if self.tabs.len() > 1 {
            self.tabs.remove(self.active);
            self.leaves.remove(&focused);
            self.active = self.active.min(self.tabs.len() - 1);
            return;
        }
        self.leaves.insert(focused, Leaf::Empty);
    }

    pub fn zoom(&mut self) {
        let tab = self.tab_mut();
        tab.zoomed = !tab.zoomed && tab.tree.panes().len() > 1;
    }

    /// Moves focus to the pane toward `toward`; false at the edge.
    pub fn go(&mut self, toward: Toward) -> bool {
        let tab = self.tab_mut();
        match tab.tree.neighbour(tab.focused, toward, NOMINAL) {
            Some(pane) => {
                tab.focused = pane;
                true
            }
            None => false,
        }
    }

    /// Moves the focused pane's divider on the `toward` side that way.
    pub fn resize(&mut self, toward: Toward) -> bool {
        let tab = self.tab_mut();
        let focused = tab.focused;
        tab.tree.resize(focused, toward, STEP)
    }

    /// Opens a tab with one empty pane, after the active one.
    pub fn new_tab(&mut self) {
        let pane = PaneId(self.next);
        self.next += 1;
        self.leaves.insert(pane, Leaf::Empty);
        self.active += 1;
        self.tabs.insert(
            self.active,
            Tab {
                tree: Tree::new(pane),
                focused: pane,
                zoomed: false,
            },
        );
    }

    /// The tab `step` on from the active one, round.
    pub fn turn(&mut self, on: bool) {
        let count = self.tabs.len();
        self.active = if on {
            (self.active + 1) % count
        } else {
            (self.active + count - 1) % count
        };
    }

    /// Goes to tab `index`, from 0; false when there is none.
    pub fn go_tab(&mut self, index: usize) -> bool {
        if index < self.tabs.len() {
            self.active = index;
            true
        } else {
            false
        }
    }

    /// The panes shown now, with their leaves: the active tab's, or only
    /// its focused one when zoomed.
    #[must_use]
    pub fn visible(&self) -> Vec<(PaneId, Leaf)> {
        let tab = self.tab();
        let panes = if tab.zoomed {
            vec![tab.focused]
        } else {
            tab.tree.panes()
        };
        panes
            .into_iter()
            .map(|p| (p, self.leaves.get(&p).copied().unwrap_or(Leaf::Empty)))
            .collect()
    }

    /// Whether `leaf` shows now.
    #[must_use]
    pub fn is_visible(&self, leaf: Leaf) -> bool {
        self.visible().iter().any(|(_, l)| *l == leaf)
    }

    /// Mends a layout read from disk: every tab's panes have leaves, the
    /// focus is on one of them, the active tab exists, IDs are fresh, and
    /// one thing shows in one place. `None` when it has no tab.
    #[must_use]
    pub fn mended(mut self) -> Option<Self> {
        if self.tabs.is_empty() {
            return None;
        }
        let mut seen = Vec::new();
        let mut top = 0;
        for tab in &mut self.tabs {
            let panes = tab.tree.panes();
            if !panes.contains(&tab.focused) {
                tab.focused = panes[0];
            }
            for pane in panes {
                top = top.max(pane.0);
                let leaf = self.leaves.entry(pane).or_insert(Leaf::Empty);
                if *leaf != Leaf::Empty && seen.contains(leaf) {
                    *leaf = Leaf::Empty;
                }
                seen.push(*leaf);
            }
        }
        let shown: Vec<PaneId> = self.tabs.iter().flat_map(|t| t.tree.panes()).collect();
        self.leaves.retain(|p, _| shown.contains(p));
        self.active = self.active.min(self.tabs.len() - 1);
        self.next = self.next.max(top + 1);
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: SessionId = SessionId([1; 16]);
    const TWO: SessionId = SessionId([2; 16]);

    #[test]
    fn a_thing_shows_in_one_place_and_closing_never_loses_the_last_pane() {
        let mut panes = Panes::default();
        panes.show(Leaf::Conversation(ONE));
        let right = panes.split(Split::Columns);
        assert_eq!(panes.leaf(), Leaf::Empty);
        panes.show(Leaf::Terminal(TermId(4)));
        // Shown already: focus goes there, nothing moves.
        panes.show(Leaf::Conversation(ONE));
        assert_eq!(panes.focused(), PaneId(1));
        assert_eq!(panes.leaves[&right], Leaf::Terminal(TermId(4)));
        assert!(panes.go(Toward::Right));
        assert_eq!(panes.focused(), right);
        panes.close();
        assert_eq!(panes.visible(), [(PaneId(1), Leaf::Conversation(ONE))]);
        panes.close();
        assert_eq!(panes.visible(), [(PaneId(1), Leaf::Empty)]);
    }

    #[test]
    fn tabs_open_turn_and_close_and_a_zoomed_tab_shows_its_focus() {
        let mut panes = Panes::default();
        panes.show(Leaf::Conversation(ONE));
        panes.new_tab();
        panes.show(Leaf::Conversation(TWO));
        panes.split(Split::Rows);
        panes.zoom();
        assert_eq!(panes.visible().len(), 1);
        panes.turn(true);
        assert_eq!(panes.active, 0);
        // Showing what another tab shows goes to that tab.
        panes.show(Leaf::Conversation(TWO));
        assert_eq!(panes.active, 1);
        assert_eq!(panes.leaf(), Leaf::Conversation(TWO));
        panes.close();
        panes.close();
        assert_eq!(panes.tabs.len(), 1);
        assert!(!panes.go_tab(1));
    }

    #[test]
    fn a_layout_read_back_is_mended_before_use() {
        let mut panes = Panes::default();
        panes.show(Leaf::Conversation(ONE));
        panes.split(Split::Columns);
        panes.show(Leaf::Terminal(TermId(2)));
        let mut read = panes.clone();
        // Written by hand: twice the same session, a focus nowhere.
        read.leaves.insert(PaneId(2), Leaf::Conversation(ONE));
        read.tabs[0].focused = PaneId(9);
        read.active = 5;
        read.next = 0;
        let mended = read.mended().unwrap();
        assert_eq!(mended.leaves[&PaneId(2)], Leaf::Empty);
        assert_eq!(mended.focused(), PaneId(1));
        assert_eq!(mended.active, 0);
        let mut mended = mended;
        assert_eq!(mended.split(Split::Rows), PaneId(3));
        let none = Panes {
            tabs: Vec::new(),
            ..Panes::default()
        };
        assert_eq!(none.mended(), None);
    }
}
