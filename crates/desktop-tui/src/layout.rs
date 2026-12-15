//! A tab's panes: a tree of splits whose leaves are panes, by ID. Pure
//! geometry: it never knows what a pane shows. Splitting, closing, moving
//! focus by direction, resizing and zooming are all done here, and the
//! rectangles each pane gets come from [`Tree::rects`].

use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};

/// A pane's ID, unique on the desk for as long as it runs and kept with
/// the layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PaneId(pub u32);

/// Which way a split lays its two sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Split {
    /// Side by side: left and right.
    Columns,
    /// One above the other.
    Rows,
}

/// A direction to move focus or a divider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Left,
    Right,
    Up,
    Down,
}

/// The smallest share of a split either side keeps, in thousandths.
const LEAST: u16 = 100;
/// How far one resize step moves a divider, in thousandths.
pub const STEP: u16 = 50;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Node {
    Pane(PaneId),
    Split {
        split: Split,
        /// The first side's share, in thousandths.
        share: u16,
        first: Box<Node>,
        second: Box<Node>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tree {
    pub root: Node,
}

impl Tree {
    #[must_use]
    pub fn new(pane: PaneId) -> Self {
        Self {
            root: Node::Pane(pane),
        }
    }

    /// Every pane, in order: left before right, top before bottom.
    #[must_use]
    pub fn panes(&self) -> Vec<PaneId> {
        let mut panes = Vec::new();
        self.root.collect(&mut panes);
        panes
    }

    #[must_use]
    pub fn contains(&self, pane: PaneId) -> bool {
        self.panes().contains(&pane)
    }

    /// Splits `at` in two along `split`: it keeps the first side, `new`
    /// takes the second with `share` thousandths left to `at`. False when
    /// `at` is not in the tree.
    pub fn split(&mut self, at: PaneId, split: Split, new: PaneId, share: u16) -> bool {
        self.root
            .split(at, split, new, share.clamp(LEAST, 1000 - LEAST))
    }

    /// Takes `pane` out; its sibling takes its place. False when it is the
    /// only pane, or not in the tree: a tab always has one.
    pub fn close(&mut self, pane: PaneId) -> bool {
        if self.root == Node::Pane(pane) {
            return false;
        }
        self.root.close(pane)
    }

    /// Each pane's rectangle in `area`.
    #[must_use]
    pub fn rects(&self, area: Rect) -> Vec<(PaneId, Rect)> {
        let mut rects = Vec::new();
        self.root.lay(area, &mut rects);
        rects
    }

    /// The pane next to `from` toward `toward` in `area`: of those whose
    /// edge touches `from`'s on that side and that overlap it across, the
    /// one overlapping most, then the nearest to its top or left.
    #[must_use]
    pub fn neighbour(&self, from: PaneId, toward: Toward, area: Rect) -> Option<PaneId> {
        let rects = self.rects(area);
        let (_, at) = *rects.iter().find(|(p, _)| *p == from)?;
        let across = |r: &Rect| -> i32 {
            let (a0, a1, b0, b1) = match toward {
                Toward::Left | Toward::Right => (at.y, at.bottom(), r.y, r.bottom()),
                Toward::Up | Toward::Down => (at.x, at.right(), r.x, r.right()),
            };
            i32::from(a1.min(b1)) - i32::from(a0.max(b0))
        };
        rects
            .iter()
            .filter(|(p, r)| {
                *p != from
                    && match toward {
                        Toward::Left => r.right() == at.x,
                        Toward::Right => r.x == at.right(),
                        Toward::Up => r.bottom() == at.y,
                        Toward::Down => r.y == at.bottom(),
                    }
                    && across(r) > 0
            })
            .max_by_key(|(_, r)| (across(r), std::cmp::Reverse((r.y, r.x))))
            .map(|(p, _)| *p)
    }

    /// The divider under cell `x`, `y` of `area`: the border cells on
    /// either side of it, as a way down the tree to its split (`false`
    /// the first side, `true` the second).
    #[must_use]
    pub fn divider_at(&self, area: Rect, x: u16, y: u16) -> Option<Vec<bool>> {
        let mut way = Vec::new();
        self.root.divider_at(area, x, y, &mut way).then_some(way)
    }

    /// Moves the divider `way` leads to so that it falls at cell `x`, `y`
    /// of `area`, as far as each side keeps its least share. False when
    /// no divider is there.
    pub fn drag(&mut self, way: &[bool], area: Rect, x: u16, y: u16) -> bool {
        let mut node = &mut self.root;
        let mut area = area;
        for &second in way {
            let Node::Split {
                split,
                share,
                first,
                second: other,
            } = node
            else {
                return false;
            };
            let (a, b) = divide(area, *split, *share);
            (node, area) = if second {
                (&mut **other, b)
            } else {
                (&mut **first, a)
            };
        }
        let Node::Split { split, share, .. } = node else {
            return false;
        };
        let (from, whole, at) = match split {
            Split::Columns => (area.x, area.width, x),
            Split::Rows => (area.y, area.height, y),
        };
        if whole == 0 {
            return false;
        }
        // The divider falls before the cell at the pointer.
        let first = u32::from(at.saturating_sub(from).min(whole));
        let wanted = u16::try_from(first * 1000 / u32::from(whole)).unwrap_or(1000);
        *share = wanted.clamp(LEAST, 1000 - LEAST);
        true
    }

    /// Moves the divider nearest `pane` on the `toward` side by `step`
    /// thousandths that way. False when no divider is there.
    pub fn resize(&mut self, pane: PaneId, toward: Toward, step: u16) -> bool {
        self.root.resize(pane, toward, step) == Resized::Done
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Resized {
    /// The pane is not under this node.
    Absent,
    /// The pane is under it, and no divider on that side was found yet.
    Under,
    Done,
}

impl Node {
    fn collect(&self, panes: &mut Vec<PaneId>) {
        match self {
            Self::Pane(p) => panes.push(*p),
            Self::Split { first, second, .. } => {
                first.collect(panes);
                second.collect(panes);
            }
        }
    }

    fn split(&mut self, at: PaneId, split: Split, new: PaneId, share: u16) -> bool {
        match self {
            Self::Pane(p) if *p == at => {
                *self = Self::Split {
                    split,
                    share,
                    first: Box::new(Self::Pane(at)),
                    second: Box::new(Self::Pane(new)),
                };
                true
            }
            Self::Pane(_) => false,
            Self::Split { first, second, .. } => {
                first.split(at, split, new, share) || second.split(at, split, new, share)
            }
        }
    }

    fn close(&mut self, pane: PaneId) -> bool {
        let Self::Split { first, second, .. } = self else {
            return false;
        };
        if **first == Self::Pane(pane) {
            *self = std::mem::replace(second.as_mut(), Self::Pane(pane));
            return true;
        }
        if **second == Self::Pane(pane) {
            *self = std::mem::replace(first.as_mut(), Self::Pane(pane));
            return true;
        }
        first.close(pane) || second.close(pane)
    }

    fn divider_at(&self, area: Rect, x: u16, y: u16, way: &mut Vec<bool>) -> bool {
        let Self::Split {
            split,
            share,
            first,
            second,
        } = self
        else {
            return false;
        };
        let (a, b) = divide(area, *split, *share);
        let (inside, on) = match split {
            Split::Columns => (
                (area.y..area.bottom()).contains(&y),
                b.x > area.x && (x == b.x || x + 1 == b.x),
            ),
            Split::Rows => (
                (area.x..area.right()).contains(&x),
                b.y > area.y && (y == b.y || y + 1 == b.y),
            ),
        };
        if inside && on {
            return true;
        }
        for (side, rect, node) in [(false, a, first), (true, b, second)] {
            if rect.contains(ratatui::layout::Position { x, y }) {
                way.push(side);
                if node.divider_at(rect, x, y, way) {
                    return true;
                }
                way.pop();
            }
        }
        false
    }

    fn lay(&self, area: Rect, rects: &mut Vec<(PaneId, Rect)>) {
        match self {
            Self::Pane(p) => rects.push((*p, area)),
            Self::Split {
                split,
                share,
                first,
                second,
            } => {
                let (a, b) = divide(area, *split, *share);
                first.lay(a, rects);
                second.lay(b, rects);
            }
        }
    }

    fn resize(&mut self, pane: PaneId, toward: Toward, step: u16) -> Resized {
        match self {
            Self::Pane(p) if *p == pane => Resized::Under,
            Self::Pane(_) => Resized::Absent,
            Self::Split {
                split,
                share,
                first,
                second,
            } => {
                let (in_first, inner) = match first.resize(pane, toward, step) {
                    Resized::Absent => (false, second.resize(pane, toward, step)),
                    found => (true, found),
                };
                match inner {
                    Resized::Done => return Resized::Done,
                    Resized::Absent => return Resized::Absent,
                    Resized::Under => {}
                }
                // This split's divider is on the pane's `toward` side when
                // the pane is in the side away from it.
                let across = matches!(
                    (split, toward),
                    (Split::Columns, Toward::Left | Toward::Right)
                        | (Split::Rows, Toward::Up | Toward::Down)
                );
                let facing = match toward {
                    Toward::Right | Toward::Down => in_first,
                    Toward::Left | Toward::Up => !in_first,
                };
                if !(across && facing) {
                    return Resized::Under;
                }
                *share = match toward {
                    Toward::Right | Toward::Down => share.saturating_add(step),
                    Toward::Left | Toward::Up => share.saturating_sub(step),
                }
                .clamp(LEAST, 1000 - LEAST);
                Resized::Done
            }
        }
    }
}

/// `area` cut along `split`, the first side getting `share` thousandths.
fn divide(area: Rect, split: Split, share: u16) -> (Rect, Rect) {
    let whole = match split {
        Split::Columns => area.width,
        Split::Rows => area.height,
    };
    let first = u16::try_from(u32::from(whole) * u32::from(share) / 1000).unwrap_or(whole);
    match split {
        Split::Columns => (
            Rect {
                width: first,
                ..area
            },
            Rect {
                x: area.x + first,
                width: whole - first,
                ..area
            },
        ),
        Split::Rows => (
            Rect {
                height: first,
                ..area
            },
            Rect {
                y: area.y + first,
                height: whole - first,
                ..area
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 40,
    };

    /// a | (b over c)
    fn three() -> Tree {
        let mut tree = Tree::new(PaneId(1));
        assert!(tree.split(PaneId(1), Split::Columns, PaneId(2), 600));
        assert!(tree.split(PaneId(2), Split::Rows, PaneId(3), 500));
        tree
    }

    #[test]
    fn splits_share_the_area_and_closing_gives_it_back() {
        let mut tree = three();
        assert_eq!(tree.panes(), [PaneId(1), PaneId(2), PaneId(3)]);
        assert_eq!(
            tree.rects(AREA),
            [
                (PaneId(1), Rect::new(0, 0, 60, 40)),
                (PaneId(2), Rect::new(60, 0, 40, 20)),
                (PaneId(3), Rect::new(60, 20, 40, 20)),
            ]
        );
        assert!(tree.close(PaneId(2)));
        assert_eq!(
            tree.rects(AREA),
            [
                (PaneId(1), Rect::new(0, 0, 60, 40)),
                (PaneId(3), Rect::new(60, 0, 40, 40)),
            ]
        );
        assert!(tree.close(PaneId(1)));
        assert_eq!(tree.rects(AREA), [(PaneId(3), AREA)]);
        // The last pane stays.
        assert!(!tree.close(PaneId(3)));
        assert!(!tree.split(PaneId(9), Split::Rows, PaneId(10), 500));
    }

    #[test]
    fn focus_moves_to_the_pane_that_touches_on_that_side() {
        let tree = three();
        assert_eq!(
            tree.neighbour(PaneId(1), Toward::Right, AREA),
            Some(PaneId(2))
        );
        assert_eq!(
            tree.neighbour(PaneId(3), Toward::Left, AREA),
            Some(PaneId(1))
        );
        assert_eq!(
            tree.neighbour(PaneId(2), Toward::Down, AREA),
            Some(PaneId(3))
        );
        assert_eq!(tree.neighbour(PaneId(3), Toward::Up, AREA), Some(PaneId(2)));
        assert_eq!(tree.neighbour(PaneId(1), Toward::Left, AREA), None);
    }

    #[test]
    fn a_divider_moves_toward_its_side_within_bounds() {
        let mut tree = three();
        assert!(tree.resize(PaneId(1), Toward::Right, STEP));
        assert_eq!(tree.rects(AREA)[0].1.width, 65);
        assert!(tree.resize(PaneId(3), Toward::Left, STEP));
        assert_eq!(tree.rects(AREA)[0].1.width, 60);
        // The rows divider, from below it.
        assert!(tree.resize(PaneId(3), Toward::Up, STEP));
        assert_eq!(tree.rects(AREA)[1].1.height, 18);
        // Nothing to the left of the leftmost pane.
        assert!(!tree.resize(PaneId(1), Toward::Left, STEP));
        for _ in 0..40 {
            tree.resize(PaneId(1), Toward::Right, STEP);
        }
        assert_eq!(tree.rects(AREA)[0].1.width, 90);
    }
}
