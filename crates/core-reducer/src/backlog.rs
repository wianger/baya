//! A terminal's history as the phone holds it (design §5): the rows near
//! where the person looks, asked of the host page by page, kept for the
//! generation they were numbered in and dropped once far from view.
//!
//! - Pages start at multiples of [`PAGE`]; a page the host cut short (its
//!   bytes bound) is completed by asking again from where it stopped.
//! - Frames say where history is ([`Backlog::follow`]). A new generation
//!   forgets everything, and the answer to an ask of another generation is
//!   dropped without a trace; rows pruned at the top are forgotten.
//! - What is in view is remembered: a page cut short, answered while the
//!   view stands still, is completed without waiting for it to move.
//! - A page that contradicts itself, or the terminal's width, is dropped
//!   and not asked again until the view moves.
//! - A page's images are those of the `image_rev` it was read at: when
//!   history's moves on, its rows stay and its images are not shown, and
//!   it is asked again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use core_schema::ids::StyleId;
use core_schema::term::{History, ImageDraw, Row, RowId, RowsRefused, Style, TermRows};

use crate::term::{add_styles, check_images, check_row};

/// Rows a page holds, and the alignment of what is asked.
pub const PAGE: u16 = 128;
/// How far past what is in view pages are fetched ahead and kept.
pub const AROUND: u64 = 8 * PAGE as u64;

/// Rows of history from `from`, with the styles they use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub from: RowId,
    pub rows: Vec<Row>,
    pub styles: BTreeMap<StyleId, Style>,
    /// Drawn over the page's rows, the first being row 0.
    pub images: Vec<ImageDraw>,
    pub image_rev: u64,
}

impl Page {
    fn end(&self) -> u64 {
        self.from.0 + self.rows.len() as u64
    }
}

/// What to ask the host for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ask {
    pub generation: u64,
    pub from: RowId,
    pub count: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Backlog {
    history: Option<History>,
    cols: u16,
    pages: BTreeMap<RowId, Arc<Page>>,
    /// Where asked pages start.
    asked: BTreeSet<RowId>,
    /// Asked and answered with nothing usable: not asked again until the
    /// view moves.
    failed: BTreeSet<RowId>,
    /// The rows last in view.
    looking: Option<(RowId, RowId)>,
}

impl Backlog {
    /// Where history is, from the latest frame of a screen `cols` wide.
    pub fn follow(&mut self, history: History, cols: u16) {
        let renumbered = self
            .history
            .is_none_or(|h| h.generation != history.generation)
            || self.cols != cols;
        if renumbered {
            *self = Self {
                looking: self.looking,
                ..Self::default()
            };
        } else {
            // Pruned rows go; a page that straddles the new first row stays
            // until the view moves past it.
            self.pages.retain(|_, p| p.end() > history.first.0);
            self.asked.retain(|from| from.0 >= history.first.0);
        }
        self.history = Some(history);
        self.cols = cols;
    }

    /// Whatever was asked and never answered is asked again (the link to
    /// the host went), and what failed may be tried again.
    pub fn unasked(&mut self) {
        self.asked.clear();
        self.failed.clear();
    }

    #[must_use]
    pub fn history(&self) -> Option<History> {
        self.history
    }

    /// Row `id`, with the styles it uses, if held.
    #[must_use]
    pub fn row(&self, id: RowId) -> Option<(&Row, &BTreeMap<StyleId, Style>)> {
        let (_, page) = self.pages.range(..=id).next_back()?;
        let at = usize::try_from(id.0 - page.from.0).ok()?;
        page.rows.get(at).map(|row| (row, &page.styles))
    }

    /// The images over rows `from..to`, each with its window (the page it
    /// came with: its geometry counts from its first row, and it is drawn
    /// only on its rows): those of pages read at the current `image_rev`.
    #[must_use]
    pub fn images(&self, from: RowId, to: RowId) -> Vec<(RowId, u32, &ImageDraw)> {
        let Some(history) = self.history else {
            return Vec::new();
        };
        let first = self
            .pages
            .range(..=from)
            .next_back()
            .map_or(from, |(start, _)| *start);
        self.pages
            .range(first..to)
            .filter(|(_, page)| page.end() > from.0 && page.image_rev == history.image_rev)
            .flat_map(|(start, page)| {
                let rows = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
                page.images.iter().map(move |image| (*start, rows, image))
            })
            .collect()
    }

    /// The view shows rows `from..to`: what to ask for so the rows around
    /// it are at hand. Pages far from it are let go.
    pub fn look(&mut self, from: RowId, to: RowId) -> Vec<Ask> {
        self.looking = Some((from, to));
        let Some(history) = self.history else {
            return Vec::new();
        };
        let lo = from.0.saturating_sub(AROUND).max(history.first.0);
        let hi = to.0.saturating_add(AROUND).min(history.top.0);
        self.pages.retain(|_, p| p.end() > lo && p.from.0 < hi);
        self.asked.retain(|a| (lo..hi).contains(&a.0));
        self.failed.retain(|a| (lo..hi).contains(&a.0));
        let mut asks = Vec::new();
        let page = u64::from(PAGE);
        let mut start = lo - lo % page;
        while start < hi {
            let end = (start + page).min(hi);
            let mut at = start.max(lo);
            // Past what is held, images current, from the page's start.
            let current = |page: &Page| page.image_rev == history.image_rev;
            while at < end {
                match self.pages.range(..=RowId(at)).next_back() {
                    Some((_, held)) if held.end() > at && current(held) => at = held.end(),
                    _ => break,
                }
            }
            if at < end && !self.asked.contains(&RowId(at)) && !self.failed.contains(&RowId(at)) {
                let stop = self
                    .pages
                    .range(RowId(at + 1)..RowId(end))
                    .find(|(_, page)| current(page))
                    .map_or(end, |(from, _)| from.0);
                self.asked.insert(RowId(at));
                asks.push(Ask {
                    generation: history.generation,
                    from: RowId(at),
                    count: u16::try_from(stop - at).unwrap_or(PAGE),
                });
            }
            start += page;
        }
        asks
    }

    /// What to ask for the rows last in view: after an answer, the rest of
    /// a page the host cut short.
    pub fn again(&mut self) -> Vec<Ask> {
        self.looking
            .map_or_else(Vec::new, |(from, to)| self.look(from, to))
    }

    /// The host's answer to `ask`: true if it holds more rows now. The
    /// answer to an ask of an earlier generation touches nothing: what is
    /// asked and failed now is of this one.
    pub fn took(&mut self, ask: Ask, answer: Result<TermRows, RowsRefused>) -> bool {
        if self.history.is_none_or(|h| h.generation != ask.generation) {
            return false;
        }
        let from = ask.from;
        self.asked.remove(&from);
        let rows = match answer {
            Ok(rows) => rows,
            Err(RowsRefused::Stale(now) | RowsRefused::Outside(now)) => {
                // The frames say so too, soon; until then, nothing is asked
                // of what is known to be gone.
                if self.history.is_some_and(|h| h.generation == now.generation) {
                    let cols = self.cols;
                    self.follow(now, cols);
                }
                self.failed.insert(from);
                return false;
            }
            Err(RowsRefused::Unavailable(_)) => {
                self.failed.insert(from);
                return false;
            }
        };
        let fits = self.history.is_some_and(|h| {
            h.generation == rows.generation
                && rows.from == from
                && rows.from.0 >= h.first.0
                && rows.from.0 + rows.rows.len() as u64 <= h.top.0
        });
        let mut styles = BTreeMap::new();
        let sound = fits
            && !rows.rows.is_empty()
            && check_images(&rows.images).is_ok()
            && add_styles(&mut styles, rows.styles).is_ok()
            && rows
                .rows
                .iter()
                .all(|row| check_row(row, self.cols, &styles).is_ok());
        if !sound {
            self.failed.insert(from);
            return false;
        }
        let page = Page {
            from: rows.from,
            rows: rows.rows,
            styles,
            images: rows.images,
            image_rev: rows.image_rev,
        };
        let end = page.end();
        self.pages
            .retain(|start, p| !(start.0 >= from.0 && p.end() <= end));
        self.pages.insert(from, Arc::new(page));
        true
    }
}

#[cfg(test)]
mod tests {
    use core_schema::term::{Cell, CellWidth, Run, StyleEntry, Underline};
    use core_schema::term::{Color, Link};

    use super::*;

    const COLS: u16 = 4;

    fn history(generation: u64, first: u64, top: u64) -> History {
        History {
            generation,
            first: RowId(first),
            top: RowId(top),
            image_rev: 0,
        }
    }

    fn row(text: &str) -> Row {
        Row {
            runs: vec![Run {
                cell: Cell {
                    grapheme: text.to_owned(),
                    width: CellWidth::Narrow,
                    style: StyleId(3),
                },
                count: COLS,
            }],
            wrapped: false,
            links: Vec::new(),
        }
    }

    /// A page asked from row `from` in `generation`.
    fn asked(generation: u64, from: u64) -> Ask {
        Ask {
            generation,
            from: RowId(from),
            count: PAGE,
        }
    }

    fn page(generation: u64, from: u64, count: u64) -> TermRows {
        TermRows {
            generation,
            from: RowId(from),
            rows: (from..from + count)
                .map(|i| row(&(i % 10).to_string()))
                .collect(),
            styles: vec![StyleEntry {
                id: StyleId(3),
                style: Style {
                    fg: Color::Default,
                    bg: Color::Default,
                    underline_color: Color::Default,
                    underline: Underline::None,
                    attrs: 0,
                },
            }],
            images: Vec::new(),
            image_rev: 0,
        }
    }

    fn image(row: i32) -> ImageDraw {
        use core_schema::ids::ImageKey;
        use core_schema::term::{CellRect, ImageLayer, ImageRect};
        ImageDraw {
            key: ImageKey([7; 32]),
            image_width: 10,
            image_height: 20,
            source: ImageRect {
                x: 0,
                y: 0,
                width: 10,
                height: 20,
            },
            x: 0,
            y: row * 20,
            width: 10,
            height: 20,
            clip: CellRect {
                col: 0,
                row,
                cols: 1,
                rows: 1,
            },
            layer: ImageLayer::BelowText,
        }
    }

    #[test]
    fn pages_around_the_view_are_asked_once_and_held() {
        let mut backlog = Backlog::default();
        backlog.follow(history(5, 0, 3000), COLS);
        let asks = backlog.look(RowId(1500), RowId(1530));
        let size = u64::from(PAGE);
        let (lo, hi) = (1500 - AROUND, 1530 + AROUND);
        assert_eq!(asks.first().unwrap().from, RowId(lo));
        assert_eq!(asks.len() as u64, (hi - 1) / size - lo / size + 1);
        assert!(asks.iter().all(|a| a.generation == 5));
        assert!(asks[1..].iter().all(|a| a.from.0 % size == 0));
        let last = asks.last().unwrap();
        assert_eq!(last.from.0 + u64::from(last.count), hi);
        assert!(
            backlog.look(RowId(1500), RowId(1530)).is_empty(),
            "asked twice"
        );

        let at = asks
            .iter()
            .find(|a| a.from.0 <= 1500 && 1500 < a.from.0 + size)
            .unwrap();
        assert!(backlog.took(*at, Ok(page(5, at.from.0, size))));
        assert_eq!(backlog.row(RowId(1501)).unwrap().0, &row("1"));
        assert!(backlog.row(RowId(1501 + size)).is_none());
    }

    #[test]
    fn a_short_page_is_completed_from_where_it_stopped() {
        let mut backlog = Backlog::default();
        backlog.follow(history(1, 0, 128), COLS);
        let asks = backlog.look(RowId(0), RowId(10));
        assert_eq!(
            asks,
            [Ask {
                generation: 1,
                from: RowId(0),
                count: 128
            }]
        );
        assert!(backlog.took(asked(1, 0), Ok(page(1, 0, 50))));
        assert_eq!(
            backlog.look(RowId(0), RowId(10)),
            [Ask {
                generation: 1,
                from: RowId(50),
                count: 78
            }]
        );
    }

    #[test]
    fn another_generation_forgets_and_is_not_taken() {
        let mut backlog = Backlog::default();
        backlog.follow(history(1, 0, 128), COLS);
        backlog.look(RowId(0), RowId(10));
        assert!(backlog.took(asked(1, 0), Ok(page(1, 0, 128))));
        backlog.follow(history(2, 0, 100), COLS);
        assert!(backlog.row(RowId(0)).is_none());
        let asks = backlog.look(RowId(0), RowId(10));
        assert!(!backlog.took(asks[0], Ok(page(1, 0, 100))));
        // A new width renumbers too.
        backlog.follow(history(2, 0, 100), COLS + 1);
        assert!(backlog.history().is_some());
        assert_ne!(backlog.look(RowId(0), RowId(10)), []);
    }

    #[test]
    fn pruned_rows_are_forgotten_and_far_ones_let_go() {
        let mut backlog = Backlog::default();
        backlog.follow(history(1, 0, 5000), COLS);
        backlog.look(RowId(0), RowId(10));
        assert!(backlog.took(asked(1, 0), Ok(page(1, 0, 128))));
        backlog.follow(history(1, 200, 5000), COLS);
        assert!(backlog.row(RowId(5)).is_none());
        backlog.follow(history(1, 0, 5000), COLS);
        backlog.look(RowId(0), RowId(10));
        assert!(backlog.took(asked(1, 0), Ok(page(1, 0, 128))));
        backlog.look(RowId(4000), RowId(4010));
        assert!(backlog.row(RowId(5)).is_none(), "kept far from view");
    }

    #[test]
    fn a_page_that_contradicts_itself_is_dropped_and_not_asked_again() {
        let mut backlog = Backlog::default();
        backlog.follow(history(1, 0, 128), COLS);
        backlog.look(RowId(0), RowId(10));
        let mut bad = page(1, 0, 128);
        bad.rows[3].links.push(Link {
            from: 3,
            to: 9,
            uri: "https://x".to_owned(),
        });
        assert!(!backlog.took(asked(1, 0), Ok(bad)));
        assert_eq!(backlog.look(RowId(0), RowId(10)), []);
        let mut unstyled = page(1, 0, 128);
        unstyled.styles.clear();
        backlog.look(RowId(500), RowId(510));
        assert!(!backlog.took(asked(1, 0), Ok(unstyled)));
    }

    #[test]
    fn refusals_say_where_history_is_now() {
        let mut backlog = Backlog::default();
        backlog.follow(history(1, 0, 1000), COLS);
        let asks = backlog.look(RowId(0), RowId(10));
        assert!(!backlog.took(asks[0], Err(RowsRefused::Outside(history(1, 600, 1000)))));
        assert_eq!(backlog.history(), Some(history(1, 600, 1000)));
        assert!(!backlog.took(
            asks[1],
            Err(RowsRefused::Unavailable("alternate screen".to_owned()))
        ));
    }

    #[test]
    fn images_of_another_revision_are_hidden_and_asked_again() {
        let mut backlog = Backlog::default();
        backlog.follow(history(1, 0, 128), COLS);
        let asks = backlog.look(RowId(0), RowId(10));
        assert_eq!(asks.len(), 1);
        let mut first = page(1, 0, 128);
        first.images.push(image(3));
        assert!(backlog.took(asked(1, 0), Ok(first)));
        assert_eq!(
            backlog.images(RowId(0), RowId(10)),
            [(RowId(0), 128, &image(3))]
        );
        assert_eq!(backlog.look(RowId(0), RowId(10)), []);

        // An image in history was deleted: the rows stay, the images go
        // until the page is read again.
        backlog.follow(
            History {
                image_rev: 1,
                ..history(1, 0, 128)
            },
            COLS,
        );
        assert_eq!(backlog.row(RowId(5)).unwrap().0, &row("5"));
        assert_eq!(backlog.images(RowId(0), RowId(10)), []);
        let again = backlog.look(RowId(0), RowId(10));
        assert_eq!(again.len(), 1);
        assert_eq!((again[0].from, again[0].count), (RowId(0), 128));
        let mut second = page(1, 0, 128);
        second.image_rev = 1;
        assert!(backlog.took(asked(1, 0), Ok(second)));
        assert_eq!(backlog.images(RowId(0), RowId(10)), []);
        assert_eq!(backlog.look(RowId(0), RowId(10)), []);

        // A page read before the frames said so is read again.
        let mut late = page(1, 0, 128);
        late.images.push(image(1));
        assert!(backlog.took(asked(1, 0), Ok(late)));
        assert_eq!(backlog.images(RowId(0), RowId(10)), []);
        assert_eq!(backlog.look(RowId(0), RowId(10)).len(), 1);

        // A page whose image is drawn from outside itself is refused.
        let mut bad = page(1, 0, 128);
        bad.image_rev = 1;
        let mut broken = image(2);
        broken.source.width = 11;
        bad.images.push(broken);
        assert!(!backlog.took(asked(1, 0), Ok(bad)));
    }

    #[test]
    fn an_answer_of_an_earlier_generation_leaves_the_new_asks_alone() {
        let mut backlog = Backlog::default();
        backlog.follow(history(1, 0, 128), COLS);
        let old = backlog.look(RowId(0), RowId(10))[0];
        backlog.follow(history(2, 0, 128), COLS);
        let new = backlog.look(RowId(0), RowId(10))[0];
        assert_eq!(new.generation, 2);
        assert!(!backlog.took(old, Err(RowsRefused::Stale(history(2, 0, 128)))));
        // The new ask is still out, and nothing of it failed.
        assert_eq!(backlog.look(RowId(0), RowId(10)), []);
        assert!(backlog.took(new, Ok(page(2, 0, 128))));
        assert_eq!(backlog.row(RowId(3)).unwrap().0, &row("3"));
    }

    #[test]
    fn a_short_page_is_followed_up_while_the_view_stands_still() {
        let mut backlog = Backlog::default();
        backlog.follow(history(1, 0, 128), COLS);
        let ask = backlog.look(RowId(0), RowId(100))[0];
        assert!(backlog.took(ask, Ok(page(1, 0, 3))));
        assert_eq!(
            backlog.again(),
            [Ask {
                generation: 1,
                from: RowId(3),
                count: 125
            }]
        );
        assert_eq!(backlog.again(), [], "asked once");
    }
}
