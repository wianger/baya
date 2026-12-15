//! Where a conversation is read from (m19, m20). The item under the
//! cursor and the first row shown are kept by the item's name, so what
//! streams in, a narrower pane, or an item that goes does not move the
//! reader. Keys move by items, which the model knows, and by rows, which
//! only the view knows: it settles them when it lays out, and lays out
//! only what it shows and what it passes on the way.

use core_schema::event::EventKey;

/// Where a conversation is read from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// The item under the cursor; `None` is the newest one.
    pub cursor: Option<EventKey>,
    /// The first row shown; `None` follows the newest rows.
    pub top: Option<Top>,
    /// Rows the keys moved the top by since the last frame.
    pub moved: isize,
    /// The cursor moved by item: the next frame brings it into sight.
    pub reveal: bool,
    /// How many items there were when reading left the newest: those
    /// since are counted as new.
    pub seen: usize,
    /// The rows the pane showed at the last frame: what a page is.
    pub height: usize,
}

/// A row: an item, where it stood when last shown (for when it goes),
/// and rows into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Top {
    pub key: EventKey,
    pub index: usize,
    pub row: usize,
}

impl Reading {
    /// It shows the newest rows, and goes on showing them as more come.
    #[must_use]
    pub fn following(&self) -> bool {
        self.top.is_none()
    }

    /// Back to the newest.
    pub fn follow(&mut self) {
        *self = Self {
            height: self.height,
            ..Self::default()
        };
    }

    /// The rows a page moves by: two of the last kept in sight.
    #[must_use]
    pub fn page(&self) -> isize {
        isize::try_from(self.height.saturating_sub(2).max(1)).unwrap_or(1)
    }
}

/// What a conversation lays out, in order: its items that show, then
/// whatever follows them (prompts queued).
pub trait Pieces {
    /// How many pieces there are.
    fn count(&self) -> usize;
    /// The item's name; `None` for what is not an item.
    fn key(&self, i: usize) -> Option<EventKey>;
    /// Piece `i` is the item `key`.
    fn is(&self, i: usize, key: &EventKey) -> bool;
    /// Its rows, the gap after it included.
    fn rows(&mut self, i: usize) -> usize;
}

/// Where a frame starts, and the reading it leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    pub reading: Reading,
    /// The piece and row at the top.
    pub at: (usize, usize),
}

fn find(pieces: &impl Pieces, top: &Top) -> usize {
    if top.index < pieces.count() && pieces.is(top.index, &top.key) {
        return top.index;
    }
    // Moved: found by name. Gone: where it stood, or the last.
    (0..pieces.count())
        .find(|&i| pieces.is(i, &top.key))
        .unwrap_or_else(|| top.index.min(pieces.count().saturating_sub(1)))
}

/// The top that shows the last `height` rows.
fn bottom(pieces: &mut impl Pieces, height: usize) -> (usize, usize) {
    let mut need = height;
    for i in (0..pieces.count()).rev() {
        let rows = pieces.rows(i);
        if rows >= need {
            return (i, rows - need);
        }
        need -= rows;
    }
    (0, 0)
}

/// `at` moved on by `by` rows, no further than the last row.
fn forward(pieces: &mut impl Pieces, (mut i, mut r): (usize, usize), by: usize) -> (usize, usize) {
    let mut by = by;
    while by > 0 {
        let left = pieces.rows(i).saturating_sub(1).saturating_sub(r);
        if by <= left {
            r += by;
            break;
        }
        if i + 1 == pieces.count() {
            r += left;
            break;
        }
        by -= left + 1;
        i += 1;
        r = 0;
    }
    (i, r)
}

/// `at` moved back by `by` rows, no further than the first.
fn back(pieces: &mut impl Pieces, (mut i, mut r): (usize, usize), by: usize) -> (usize, usize) {
    let mut by = by;
    while by > 0 {
        if by <= r {
            r -= by;
            break;
        }
        if i == 0 {
            r = 0;
            break;
        }
        by -= r + 1;
        i -= 1;
        r = pieces.rows(i).saturating_sub(1);
    }
    (i, r)
}

/// Settles what the keys asked of `reading` in a pane of `height` rows.
pub fn settle(reading: &Reading, pieces: &mut impl Pieces, height: usize) -> Settled {
    let mut out = Reading {
        moved: 0,
        reveal: false,
        height,
        ..reading.clone()
    };
    let n = pieces.count();
    if n == 0 {
        out.top = None;
        out.cursor = None;
        return Settled {
            reading: out,
            at: (0, 0),
        };
    }
    let last = bottom(pieces, height);
    let mut at = match &reading.top {
        None => last,
        Some(top) => {
            let i = find(pieces, top);
            (i, top.row.min(pieces.rows(i).saturating_sub(1)))
        }
    };
    let moved = reading.moved;
    if moved > 0 {
        at = forward(pieces, at, moved.unsigned_abs());
    } else if moved < 0 {
        at = back(pieces, at, moved.unsigned_abs());
    }
    let cursor = reading
        .cursor
        .as_ref()
        .and_then(|key| (0..n).rev().find(|&i| pieces.is(i, key)));
    if reading.reveal
        && let Some(c) = cursor
    {
        at = reveal(pieces, at, c, height);
    }
    // Never past the last row: the rows below the newest are empty.
    if at > last {
        at = last;
    }
    let paged_to_the_end = moved > 0 && at == last;
    let stays = reading.top.is_none() && moved == 0 && !reading.reveal;
    if paged_to_the_end || stays {
        let seen = reading.seen;
        out.follow();
        out.seen = seen;
        return Settled {
            reading: out,
            at: last,
        };
    }
    if reading.top.is_none() {
        // Leaving the newest: what comes from now on is new.
        out.seen = n;
    }
    out.top = pieces.key(at.0).map(|key| Top {
        key,
        index: at.0,
        row: at.1,
    });
    if out.top.is_none() {
        // Not an item at the top: what is queued, below them all.
        out.follow();
        return Settled {
            reading: out,
            at: last,
        };
    }
    if moved != 0 {
        // Paged: the cursor is the first item that starts in sight, or
        // the one the top is in.
        let starts = if at.1 == 0 { at.0 } else { at.0 + 1 };
        let ends = forward(pieces, at, height.saturating_sub(1)).0;
        let pick = if starts <= ends && pieces.key(starts).is_some() {
            starts
        } else {
            at.0
        };
        out.cursor = pieces.key(pick);
    }
    Settled { reading: out, at }
}

/// `at`, moved as little as it takes for item `c` to show: its top, or
/// as much of it as fits from its top.
fn reveal(pieces: &mut impl Pieces, at: (usize, usize), c: usize, height: usize) -> (usize, usize) {
    if (c, 0) <= at {
        return (c, 0);
    }
    // Its last row, its gap left out.
    let rows = pieces.rows(c);
    let gap = usize::from(c + 1 < pieces.count());
    let content = rows.saturating_sub(gap).max(1);
    if content >= height {
        return (c, 0);
    }
    let end = (c, content - 1);
    // The rows from `at` to its end, as far as a pane holds.
    let fits = forward(pieces, at, height.saturating_sub(1));
    if end <= fits {
        at
    } else {
        back(pieces, end, height.saturating_sub(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::ids::MessageId;

    /// Items of so many rows each, gaps included.
    struct Rows(Vec<usize>);

    fn key(i: usize) -> EventKey {
        EventKey::Message(MessageId(format!("m{i}")))
    }

    impl Pieces for Rows {
        fn count(&self) -> usize {
            self.0.len()
        }
        fn key(&self, i: usize) -> Option<EventKey> {
            Some(key(i))
        }
        fn is(&self, i: usize, k: &EventKey) -> bool {
            key(i) == *k
        }
        fn rows(&mut self, i: usize) -> usize {
            self.0[i]
        }
    }

    /// The items of `Rows` but the second.
    struct Without(Rows);
    impl Pieces for Without {
        fn count(&self) -> usize {
            self.0.0.len() - 1
        }
        fn key(&self, i: usize) -> Option<EventKey> {
            Some(key(if i >= 1 { i + 1 } else { i }))
        }
        fn is(&self, i: usize, k: &EventKey) -> bool {
            self.key(i).as_ref() == Some(k)
        }
        fn rows(&mut self, i: usize) -> usize {
            self.0.rows(if i >= 1 { i + 1 } else { i })
        }
    }

    fn at(i: usize, row: usize) -> Top {
        Top {
            key: key(i),
            index: i,
            row,
        }
    }

    #[test]
    fn following_shows_the_last_rows_and_stays() {
        let mut rows = Rows(vec![5, 5, 5]);
        let settled = settle(&Reading::default(), &mut rows, 7);
        assert_eq!(settled.at, (1, 3));
        assert!(settled.reading.following());
    }

    #[test]
    fn a_page_up_leaves_the_newest_and_a_page_down_to_the_end_comes_back() {
        let mut rows = Rows(vec![5, 5, 5]);
        let up = Reading {
            moved: -4,
            ..Reading::default()
        };
        let settled = settle(&up, &mut rows, 7);
        assert_eq!(settled.at, (0, 4));
        assert_eq!(settled.reading.top, Some(at(0, 4)));
        assert_eq!(settled.reading.seen, 3);
        // The cursor: the first item that starts in sight.
        assert_eq!(settled.reading.cursor, Some(key(1)));
        let down = Reading {
            moved: 100,
            ..settled.reading
        };
        let settled = settle(&down, &mut rows, 7);
        assert!(settled.reading.following());
        assert_eq!(settled.at, (1, 3));
    }

    #[test]
    fn every_row_of_a_tall_item_is_paged_through() {
        let mut rows = Rows(vec![2, 40, 2]);
        let mut reading = Reading {
            top: Some(at(0, 0)),
            ..Reading::default()
        };
        let mut seen = Vec::new();
        for _ in 0..20 {
            reading.moved = 8;
            let settled = settle(&reading, &mut rows, 10);
            seen.push(settled.at);
            if settled.reading.following() {
                break;
            }
            reading = settled.reading;
        }
        // Each page eight rows on, none skipped, until the end.
        assert_eq!(seen[..5], [(1, 6), (1, 14), (1, 22), (1, 30), (1, 32)]);
        assert_eq!(seen.last(), Some(&(1, 32)));
    }

    #[test]
    fn an_anchor_holds_while_items_grow_and_come_and_go() {
        let reading = Reading {
            top: Some(at(1, 2)),
            ..Reading::default()
        };
        // More below, and the item above grown: the same place shows.
        let mut grown = Rows(vec![9, 5, 5, 5, 5]);
        assert_eq!(settle(&reading, &mut grown, 4).at, (1, 2));
        // Item 1 gone: its name is not found; where it stood shows.
        let settled = settle(&reading, &mut Without(Rows(vec![5, 5, 5, 5])), 4);
        assert_eq!(settled.at, (1, 2));
        assert_eq!(settled.reading.top.unwrap().key, key(2));
    }

    #[test]
    fn a_cursor_moved_by_item_is_brought_into_sight() {
        let mut rows = Rows(vec![3, 3, 3, 3, 3]);
        // Above the top: its top.
        let up = Reading {
            top: Some(at(3, 0)),
            cursor: Some(key(1)),
            reveal: true,
            ..Reading::default()
        };
        assert_eq!(settle(&up, &mut rows, 4).at, (1, 0));
        // Below: just enough that its last line shows.
        let down = Reading {
            top: Some(at(0, 0)),
            cursor: Some(key(2)),
            reveal: true,
            ..Reading::default()
        };
        assert_eq!(settle(&down, &mut rows, 4).at, (1, 1));
        // On a short conversation the top stays and so does the cursor.
        let mut short = Rows(vec![2, 2]);
        let settled = settle(
            &Reading {
                cursor: Some(key(0)),
                reveal: true,
                ..Reading::default()
            },
            &mut short,
            10,
        );
        assert_eq!(
            (settled.at, settled.reading.cursor.clone()),
            ((0, 0), Some(key(0)))
        );
        assert!(!settled.reading.following());
    }
}
