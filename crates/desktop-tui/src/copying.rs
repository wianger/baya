//! Copy mode on a terminal's pane (round M, M7b): its screen frozen as it
//! was on entering, the history above it read in pages from the
//! terminal's engine, a cursor moved over both. Live output goes on
//! underneath and is counted, never spliced in; history pruned or
//! renumbered meanwhile is said, and what is held stays.
//!
//! A selection runs from where it was started to the cursor: by
//! characters (soft wraps joined, as core-reducer's selection reads text,
//! shared with the phone), by whole lines, or a block of columns.
//!
//! `/` finds down, `?` up, round past either end as vi does; `n` again,
//! `N` the other way. The rows held are searched here; the history not
//! held is searched on the engine's thread, a slice at a time, and the
//! next key cancels a search.

use std::collections::BTreeMap;
use std::ops::Range;

use core_reducer::selection::{self, Point, Span};
use core_schema::ids::TermId;
use core_schema::term::{
    CellWidth, Row, RowId, RowsRefused, StyleEntry, TermModes, TermRows, TermSnapshot,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::finding::{self, Hit, Query};

/// History rows asked for at once, and how far beyond the view they are
/// read ahead.
pub const PAGE_ROWS: u16 = 200;

/// A page of history rows held, with the styles they use.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Page {
    rows: Vec<Row>,
    styles: Vec<StyleEntry>,
}

/// Copy mode on one terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copying {
    pub term: TermId,
    /// The attachment whose screen was frozen.
    pub attach: u64,
    /// The screen as it was on entering.
    pub frozen: TermSnapshot,
    /// History pages of the frozen screen's generation, by first row.
    pages: BTreeMap<u64, Page>,
    /// The oldest row that may still be read.
    first: u64,
    /// No more history can be read: the alternate screen was shown, or
    /// the history was renumbered.
    closed: bool,
    /// The view's top row.
    pub top: u64,
    /// The cursor: a row and a column.
    pub cursor: (u64, u16),
    /// Rows the live screen moved on since entering.
    pub newer: u64,
    /// What the view cannot show, and why.
    pub said: Option<String>,
    /// The first row of the page asked for and not yet given.
    asking: Option<u64>,
    /// A selection: how it runs, and where it was started.
    pub selecting: Option<(Kind, (u64, u16))>,
    /// What is being typed to find: up or not, and the text.
    pub typing: Option<(bool, String)>,
    /// The last thing found, and which way.
    pub sought: Option<(Query, bool)>,
    /// The match the cursor went to.
    pub hit: Option<Hit>,
    /// A search going on.
    search: Option<Search>,
    /// Searches started, each one's slices numbered by it.
    tickets: u64,
    /// What a search ended with, to say once.
    pub told: Option<String>,
    /// Opened by the wheel: scrolled back down to the end, it closes.
    pub by_wheel: bool,
}

/// Rows searched at once on the engine's thread.
pub const SLICE_ROWS: u64 = 500;

/// A search going on: what is left of it, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Search {
    ticket: u64,
    query: Query,
    backward: bool,
    /// What is still to search, the next first.
    left: Vec<Stretch>,
    /// The slice to ask of the engine, and whether it was asked.
    asked: Option<(Range<u64>, bool)>,
}

/// Rows still to search.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stretch {
    rows: Range<u64>,
    /// What a match must be past.
    bound: Option<(u64, u16)>,
    /// Reached round past an end.
    round: bool,
}

/// What to save: text at hand, or history the engine's thread reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exporting {
    Text(String),
    Read(Export),
    /// Not now, and why.
    Refused(&'static str),
}

/// Everything a terminal keeps, read on the engine's thread: its history
/// in the frozen generation, then the frozen screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub generation: u64,
    pub history: Range<u64>,
    pub screen: Vec<Row>,
}

/// A slice of history to search on the engine's thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Find {
    pub ticket: u64,
    pub generation: u64,
    pub query: Query,
    /// The rows a match must start on.
    pub rows: Range<u64>,
    /// The rows to read: those and some around them, lines running over.
    pub read: Range<u64>,
    pub backward: bool,
    pub bound: Option<(u64, u16)>,
}

/// How a selection runs from where it was started to the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Character by character, lines read as the terminal wrapped them.
    Chars,
    /// Whole lines.
    Lines,
    /// The same columns of every row.
    Block,
}

/// What a key did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Moved,
    Leave,
    /// The selection's text to copy, and whether copy mode ends.
    Copy {
        text: String,
        leave: bool,
    },
    /// Nothing done, and why.
    Said(&'static str),
    /// A link to open, checked.
    Open(String),
    /// Save the selection, or everything, to a file and open it.
    Export,
    /// Not a key of copy mode.
    Unknown,
}

/// Word motions look this many rows either way from the cursor.
const WORD_ROWS: u64 = 100;

/// A cell's class for word motions: blank, a word's, or a mark's.
fn class(text: &str) -> u8 {
    match text.chars().next() {
        None => 0,
        Some(c) if c.is_whitespace() => 0,
        Some(c) if c.is_alphanumeric() || c == '_' => 1,
        Some(_) => 2,
    }
}

/// Each cell of `row` that starts a character: its column, width and
/// class; a wide character's pad is none.
fn cells(row: &Row) -> Vec<(u16, u16, u8)> {
    let mut out = Vec::new();
    let mut col = 0u16;
    for run in &row.runs {
        let width = u16::try_from(run.cell.width.columns()).unwrap_or(1);
        for _ in 0..run.count {
            if run.cell.width != CellWidth::WrapPad {
                out.push((col, width, class(&run.cell.grapheme)));
            }
            col = col.saturating_add(width);
        }
    }
    out
}

impl Copying {
    /// Copy mode on `screen`, `term`'s through `attach`, the cursor where
    /// the terminal's was.
    #[must_use]
    pub fn new(term: TermId, attach: u64, screen: TermSnapshot) -> Self {
        let history = screen.history;
        let alternate = screen.modes.bits & TermModes::ALT_SCREEN != 0;
        let cursor = (
            history.top.0 + u64::from(screen.cursor.row.min(screen.rows.saturating_sub(1))),
            screen.cursor.col.min(screen.cols.saturating_sub(1)),
        );
        Self {
            term,
            attach,
            pages: BTreeMap::new(),
            first: history.first.0,
            closed: alternate,
            top: history.top.0,
            cursor,
            newer: 0,
            said: alternate
                .then(|| "A full-screen program shows: only its screen can be read.".to_owned()),
            asking: None,
            selecting: None,
            typing: None,
            sought: None,
            hit: None,
            search: None,
            tickets: 0,
            told: None,
            by_wheel: false,
            frozen: screen,
        }
    }

    /// The rows the view shows at once.
    #[must_use]
    pub fn height(&self) -> u16 {
        self.frozen.rows.max(1)
    }

    /// The oldest row the view may go to.
    fn lowest(&self) -> u64 {
        if self.closed {
            // Only what is held, or the screen.
            return self.pages.keys().next().map_or(self.screen_top(), |from| {
                (*from).max(self.first).min(self.screen_top())
            });
        }
        self.first
    }

    fn screen_top(&self) -> u64 {
        self.frozen.history.top.0
    }

    /// The newest row: the frozen screen's last.
    fn highest(&self) -> u64 {
        self.screen_top() + u64::from(self.height()) - 1
    }

    /// Row `id` and the styles it uses, if held.
    #[must_use]
    pub fn row(&self, id: u64) -> Option<(&Row, &[StyleEntry])> {
        let top = self.screen_top();
        if id >= top {
            let row = self.frozen.lines.get(usize::try_from(id - top).ok()?)?;
            return Some((row, &self.frozen.styles));
        }
        let (from, page) = self.pages.range(..=id).next_back()?;
        let row = page.rows.get(usize::try_from(id - from).ok()?)?;
        Some((row, &page.styles))
    }

    /// Takes a key; what it did.
    pub fn key(&mut self, key: KeyEvent) -> Step {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.typing.is_some() {
            return self.type_key(key, ctrl);
        }
        // The next key ends a search going on.
        if self.search.take().is_some() {
            self.told = Some("Search cancelled.".to_owned());
        }
        let height = i64::from(self.height());
        let half = (height / 2).max(1);
        let page = (height - 2).max(1);
        match key.code {
            KeyCode::Esc if self.selecting.is_some() => self.selecting = None,
            KeyCode::Char('q') | KeyCode::Esc => return Step::Leave,
            KeyCode::Char('v') if ctrl => self.select(Kind::Block),
            KeyCode::Char('v') => self.select(Kind::Chars),
            KeyCode::Char('V') => self.select(Kind::Lines),
            KeyCode::Char('y') | KeyCode::Enter => {
                return match self.selected_text() {
                    Ok(text) => Step::Copy {
                        text,
                        leave: key.code == KeyCode::Enter,
                    },
                    Err(why) => Step::Said(why),
                };
            }
            KeyCode::Char('/') => self.typing = Some((false, String::new())),
            KeyCode::Char('?') => self.typing = Some((true, String::new())),
            KeyCode::Char('n' | 'N') if !ctrl => {
                let Some((query, backward)) = self.sought.clone() else {
                    return Step::Said("Nothing sought yet: / or ? finds.");
                };
                self.start(query, backward != (key.code == KeyCode::Char('N')));
            }
            KeyCode::Char('o') if !ctrl => {
                return match self.link() {
                    None => Step::Said("No link under the cursor."),
                    Some(uri) => match crate::opener::checked(&uri) {
                        Ok(_) => Step::Open(uri),
                        Err(why) => Step::Said(why),
                    },
                };
            }
            KeyCode::Char('Y') => {
                return match self.link() {
                    None => Step::Said("No link under the cursor."),
                    Some(text) => Step::Copy { text, leave: false },
                };
            }
            KeyCode::Char('E') => return Step::Export,
            KeyCode::Char('w') if !ctrl => self.word(Motion::Next),
            KeyCode::Char('b') if !ctrl => self.word(Motion::Back),
            KeyCode::Char('e') if !ctrl => self.word(Motion::End),
            KeyCode::Char('j') | KeyCode::Down if !ctrl => self.down(1),
            KeyCode::Char('k') | KeyCode::Up if !ctrl => self.down(-1),
            KeyCode::Char('h') | KeyCode::Left if !ctrl => self.right(-1),
            KeyCode::Char('l') | KeyCode::Right if !ctrl => self.right(1),
            KeyCode::Char('d') if ctrl => self.scroll(half),
            KeyCode::Char('u') if ctrl => self.scroll(-half),
            KeyCode::Char('f') if ctrl => self.scroll(page),
            KeyCode::PageDown => self.scroll(page),
            KeyCode::Char('b') if ctrl => self.scroll(-page),
            KeyCode::PageUp => self.scroll(-page),
            KeyCode::Char('g') | KeyCode::Home => self.go_to(self.lowest()),
            KeyCode::Char('G') | KeyCode::End => self.go_to(self.highest()),
            KeyCode::Char('H') => self.cursor.0 = self.top,
            KeyCode::Char('M') => self.cursor.0 = self.top + u64::from(self.height()) / 2,
            KeyCode::Char('L') => self.cursor.0 = self.top + u64::from(self.height()) - 1,
            KeyCode::Char('0') => self.cursor.1 = 0,
            KeyCode::Char('^') => self.cursor.1 = self.first_text(),
            KeyCode::Char('$') => self.cursor.1 = self.last_text(),
            _ => return Step::Unknown,
        }
        self.settle();
        Step::Moved
    }

    /// A key while what to find is typed.
    fn type_key(&mut self, key: KeyEvent, ctrl: bool) -> Step {
        let Some((backward, text)) = self.typing.as_mut() else {
            return Step::Unknown;
        };
        match key.code {
            KeyCode::Esc => self.typing = None,
            KeyCode::Backspace if text.is_empty() => self.typing = None,
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char('u') if ctrl => text.clear(),
            KeyCode::Char(c) if !ctrl => text.push(c),
            KeyCode::Enter => {
                let backward = *backward;
                let typed = Query::new(text);
                self.typing = None;
                // Nothing typed finds the last again, this way.
                let Some(query) = typed.or_else(|| self.sought.take().map(|(q, _)| q)) else {
                    return Step::Said("Nothing sought yet: type what to find.");
                };
                self.sought = Some((query.clone(), backward));
                self.start(query, backward);
            }
            _ => return Step::Unknown,
        }
        Step::Moved
    }

    /// Searches from the cursor, round past the end.
    fn start(&mut self, query: Query, backward: bool) {
        self.tickets += 1;
        let (lowest, highest) = (self.lowest(), self.highest());
        let at = self.cursor;
        let (before, after) = (lowest..at.0 + 1, at.0..highest + 1);
        let left = if backward {
            vec![
                Stretch {
                    rows: before,
                    bound: Some(at),
                    round: false,
                },
                Stretch {
                    rows: after,
                    bound: None,
                    round: true,
                },
            ]
        } else {
            vec![
                Stretch {
                    rows: after,
                    bound: Some(at),
                    round: false,
                },
                Stretch {
                    rows: before,
                    bound: None,
                    round: true,
                },
            ]
        };
        self.search = Some(Search {
            ticket: self.tickets,
            query,
            backward,
            left,
            asked: None,
        });
        self.advance();
    }

    /// Whether a search goes on.
    #[must_use]
    pub fn searching(&self) -> bool {
        self.search.is_some()
    }

    /// Searches what is held, up to a slice that is not.
    fn advance(&mut self) {
        let lowest = self.lowest();
        let screen_top = self.screen_top();
        loop {
            let Some(search) = self.search.as_ref() else {
                return;
            };
            if search.asked.is_some() {
                return;
            }
            let Some(Stretch {
                rows,
                bound,
                round: wrapped,
            }) = search.left.first().cloned()
            else {
                let text = search.query.text.clone();
                self.search = None;
                self.hit = None;
                self.told = Some(format!("Not found: {text}"));
                return;
            };
            let (query, backward) = (search.query.clone(), search.backward);
            // Rows dropped meanwhile are not searched.
            let rows = rows.start.max(lowest)..rows.end;
            if rows.is_empty() {
                if let Some(search) = self.search.as_mut() {
                    search.left.remove(0);
                }
                continue;
            }
            // The next slice that way, never over the screen's top.
            let slice = if backward {
                let mut from = rows.end.saturating_sub(SLICE_ROWS).max(rows.start);
                if rows.end > screen_top && from < screen_top {
                    from = screen_top;
                }
                from..rows.end
            } else {
                let mut to = (rows.start + SLICE_ROWS).min(rows.end);
                if rows.start < screen_top && to > screen_top {
                    to = screen_top;
                }
                rows.start..to
            };
            let held = slice.clone().all(|id| self.row(id).is_some());
            if !held && !self.closed {
                if let Some(search) = self.search.as_mut() {
                    search.asked = Some((slice, false));
                }
                return;
            }
            let found = finding::find(
                |id| self.row(id).map(|(r, _)| r),
                slice.clone(),
                &query,
                backward,
                bound,
            );
            self.searched(slice, found, wrapped);
        }
    }

    /// A slice searched: what it found, if anything.
    fn searched(&mut self, slice: Range<u64>, found: Option<Hit>, wrapped: bool) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        search.asked = None;
        if let Some(hit) = found {
            let backward = search.backward;
            self.search = None;
            self.go_to_hit(hit);
            if wrapped {
                self.told = Some(if backward {
                    "Found round from the newest line.".to_owned()
                } else {
                    "Found round from the oldest line.".to_owned()
                });
            }
            return;
        }
        if let Some(first) = search.left.first_mut() {
            first.rows = if search.backward {
                first.rows.start..slice.start.max(first.rows.start)
            } else {
                slice.end.min(first.rows.end)..first.rows.end
            };
        }
    }

    /// The cursor to `hit`, the view brought round it if it was not there.
    fn go_to_hit(&mut self, hit: Hit) {
        self.hit = Some(hit);
        self.cursor = hit.0;
        let height = u64::from(self.height());
        if hit.0.0 < self.top || hit.0.0 >= self.top + height {
            self.top = self.clamp_top(hit.0.0.saturating_sub(height / 2));
        }
        self.settle();
    }

    /// The slice to search on the engine's thread, once.
    pub fn finding(&mut self) -> Option<Find> {
        let lowest = self.lowest();
        let screen_top = self.screen_top();
        let generation = self.frozen.history.generation;
        let search = self.search.as_mut()?;
        let (rows, sent) = search.asked.as_mut()?;
        // Asked once; the slice stays until its answer.
        if *sent {
            return None;
        }
        *sent = true;
        let rows = rows.clone();
        let bound = search.left.first()?.bound;
        let read = rows.start.saturating_sub(selection::LINE_ROWS).max(lowest)
            ..(rows.end + selection::LINE_ROWS).min(screen_top);
        let find = Find {
            ticket: search.ticket,
            generation,
            query: search.query.clone(),
            rows,
            read,
            backward: search.backward,
            bound,
        };
        Some(find)
    }

    /// What the engine's thread found in a slice, or why it could not
    /// search it.
    pub fn found(&mut self, ticket: u64, found: Result<Option<Hit>, RowsRefused>) {
        let Some(search) = self.search.as_ref().filter(|s| s.ticket == ticket) else {
            return;
        };
        let Some((slice, _)) = search.asked.clone() else {
            return;
        };
        let wrapped = search.left.first().is_some_and(|l| l.round);
        match found {
            Ok(found) => self.searched(slice, found, wrapped),
            Err(refused) => {
                if let Some(search) = self.search.as_mut() {
                    search.asked = None;
                }
                match refused {
                    RowsRefused::Outside(history)
                        if history.generation == self.frozen.history.generation =>
                    {
                        self.pruned(history.first.0);
                    }
                    RowsRefused::Unavailable(why) => {
                        self.closed = true;
                        self.said = Some(format!("No more history: {why}."));
                    }
                    RowsRefused::Outside(_) | RowsRefused::Stale(_) => self.renumbered(),
                }
            }
        }
        self.advance();
    }

    /// The columns of row `id` matches cover, and whether each is the
    /// match the cursor went to.
    #[must_use]
    pub fn matched(&self, id: u64) -> Vec<(Range<u16>, bool)> {
        let Some((query, _)) = &self.sought else {
            return Vec::new();
        };
        finding::covered(
            |r| self.row(r).map(|(row, _)| row),
            id,
            self.frozen.cols,
            query,
        )
        .into_iter()
        .map(|(cols, hit)| (cols, Some(hit) == self.hit))
        .collect()
    }

    /// What to save: the selection, else everything kept.
    #[must_use]
    pub fn export(&self) -> Exporting {
        if self.selecting.is_some() {
            return match self.selected_text() {
                Ok(text) => Exporting::Text(text),
                Err(why) => Exporting::Refused(why),
            };
        }
        if self.closed {
            // Only what is held can be read.
            let rows: Vec<&Row> = (self.lowest()..=self.highest())
                .filter_map(|id| self.row(id).map(|(row, _)| row))
                .collect();
            return Exporting::Text(all_text(&rows));
        }
        Exporting::Read(Export {
            generation: self.frozen.history.generation,
            history: self.first..self.screen_top(),
            screen: self.frozen.lines.clone(),
        })
    }

    /// The link under the cursor: one a program marked, else an address
    /// in the text, over the rows its line wraps on.
    #[must_use]
    pub fn link(&self) -> Option<String> {
        let (rows, _, index) =
            selection::line(RowId(self.cursor.0), |r| self.row(r.0).map(|(row, _)| row))?;
        core_reducer::links::link_at(&rows, index, self.cursor.1)
    }

    /// Starts a selection of `kind` at the cursor; the same kind again
    /// ends it, another changes it.
    fn select(&mut self, kind: Kind) {
        self.selecting = match self.selecting {
            Some((was, _)) if was == kind => None,
            Some((_, at)) => Some((kind, at)),
            None => Some((kind, self.cursor)),
        };
    }

    /// The columns of row `id` the selection covers.
    #[must_use]
    pub fn selected(&self, id: u64) -> Option<Range<u16>> {
        let (kind, at) = self.selecting?;
        let cols = self.frozen.cols;
        let (top, bottom) = (at.0.min(self.cursor.0), at.0.max(self.cursor.0));
        if id < top || id > bottom {
            return None;
        }
        match kind {
            Kind::Chars => self.span(at).on(RowId(id), cols),
            Kind::Lines => Some(0..cols),
            Kind::Block => {
                let (from, to) = self.columns(at);
                Some(from..to)
            }
        }
    }

    /// A character selection from `at` to the cursor, both cells in.
    fn span(&self, at: (u64, u16)) -> Span {
        let (start, end) = if at <= self.cursor {
            (at, self.cursor)
        } else {
            (self.cursor, at)
        };
        let (from, _) = self.cell_at(start);
        let (to_start, width) = self.cell_at(end);
        Span {
            anchor: Point {
                row: RowId(start.0),
                col: from,
            },
            head: Point {
                row: RowId(end.0),
                col: to_start + width,
            },
        }
    }

    /// A block's columns: from its first, to past its last.
    fn columns(&self, at: (u64, u16)) -> (u16, u16) {
        let from = at.1.min(self.cursor.1);
        (from, at.1.max(self.cursor.1).saturating_add(1))
    }

    /// The cell covering column `at.1` of row `at.0`: where it starts,
    /// how wide.
    fn cell_at(&self, at: (u64, u16)) -> (u16, u16) {
        self.row(at.0)
            .and_then(|(row, _)| {
                cells(row)
                    .into_iter()
                    .find(|(col, width, _)| (*col..col + width).contains(&at.1))
            })
            .map_or((at.1, 1), |(col, width, _)| (col, width))
    }

    /// The selection's text, or why there is none.
    fn selected_text(&self) -> Result<String, &'static str> {
        let Some((kind, at)) = self.selecting else {
            return Err("Nothing selected: v, V or Ctrl+v starts a selection.");
        };
        let (top, bottom) = (at.0.min(self.cursor.0), at.0.max(self.cursor.0));
        let rows: Option<Vec<&Row>> = (top..=bottom)
            .map(|id| self.row(id).map(|(row, _)| row))
            .collect();
        let Some(rows) = rows else {
            return Err("Part of the selection is still being read: y again in a moment.");
        };
        Ok(match kind {
            Kind::Chars => selection::text(&self.span(at), &rows),
            Kind::Lines => {
                let span = Span {
                    anchor: Point {
                        row: RowId(top),
                        col: 0,
                    },
                    head: Point {
                        row: RowId(bottom),
                        col: u16::MAX,
                    },
                };
                selection::text(&span, &rows)
            }
            Kind::Block => block(&rows, self.columns(at)),
        })
    }

    /// Moves the cursor by a word.
    fn word(&mut self, motion: Motion) {
        let lowest = self.lowest().max(self.cursor.0.saturating_sub(WORD_ROWS));
        let highest = self.highest().min(self.cursor.0 + WORD_ROWS);
        // Every cell from `lowest` to `highest`, a line's end a blank.
        let mut line: Vec<(Option<(u64, u16)>, u8)> = Vec::new();
        let mut here = None;
        for id in lowest..=highest {
            let Some((row, _)) = self.row(id) else {
                line.push((None, 0));
                continue;
            };
            for (col, width, class) in cells(row) {
                if id == self.cursor.0 && (col..col + width).contains(&self.cursor.1) {
                    here = Some(line.len());
                }
                line.push((Some((id, col)), class));
            }
            if !row.wrapped {
                line.push((None, 0));
            }
        }
        let Some(mut i) = here else { return };
        let class = |i: usize| line[i].1;
        let last = line.len() - 1;
        match motion {
            Motion::Next => {
                let started = class(i);
                while started != 0 && i < last && class(i + 1) == started {
                    i += 1;
                }
                i += 1;
                while i <= last && class(i) == 0 {
                    i += 1;
                }
            }
            Motion::End => {
                i += 1;
                while i <= last && class(i) == 0 {
                    i += 1;
                }
                while i < last && class(i + 1) == class(i) {
                    i += 1;
                }
            }
            Motion::Back => {
                if i == 0 {
                    return;
                }
                i -= 1;
                while i > 0 && class(i) == 0 {
                    i -= 1;
                }
                while i > 0 && class(i - 1) == class(i) && class(i) != 0 {
                    i -= 1;
                }
            }
        }
        if let Some(&(Some(at), class)) = line.get(i)
            && class != 0
        {
            self.cursor = at;
        }
    }

    /// Moves the cursor `by` rows, the view following.
    fn down(&mut self, by: i64) {
        self.cursor.0 = self.clamp(self.cursor.0.saturating_add_signed(by));
    }

    fn right(&mut self, by: i64) {
        let last = self.frozen.cols.saturating_sub(1);
        self.cursor.1 = self
            .cursor
            .1
            .saturating_add_signed(i16::try_from(by).unwrap_or_default())
            .min(last);
    }

    /// The row and column under cell `col`, `row` of the view.
    #[must_use]
    pub fn under(&self, col: u16, row: u16) -> (u64, u16) {
        (
            (self.top + u64::from(row)).min(self.highest()),
            col.min(self.frozen.cols.saturating_sub(1)),
        )
    }

    /// The cursor to `at`, the view following; a pointer's.
    pub fn point(&mut self, at: (u64, u16)) {
        self.cursor = at;
        self.settle();
    }

    /// Starts selecting by characters at `at`, the cursor there.
    pub fn select_from(&mut self, at: (u64, u16)) {
        self.selecting = Some((Kind::Chars, at));
        self.point(at);
    }

    /// The selection's text to copy: the same as `y` copies.
    ///
    /// # Errors
    /// Nothing is selected, or part of it is still being read.
    pub fn selection(&self) -> Result<String, &'static str> {
        self.selected_text()
    }

    /// Moves the view and the cursor `by` rows, as the wheel does; true
    /// when copy mode the wheel opened comes back down to the end.
    pub fn scroll_by(&mut self, by: i64) -> bool {
        let last_top = self.highest() + 1 - u64::from(self.height());
        if self.by_wheel && by > 0 && self.top >= last_top {
            return true;
        }
        self.scroll(by);
        self.settle();
        false
    }

    /// Moves the view and the cursor `by` rows.
    fn scroll(&mut self, by: i64) {
        let before = self.top;
        self.top = self.clamp_top(self.top.saturating_add_signed(by));
        let moved =
            i64::try_from(self.top).unwrap_or(i64::MAX) - i64::try_from(before).unwrap_or(i64::MAX);
        // At an end the cursor goes the rest of the way.
        let rest = if moved == by { 0 } else { by - moved };
        self.cursor.0 = self.clamp(self.cursor.0.saturating_add_signed(moved + rest));
    }

    fn go_to(&mut self, row: u64) {
        self.cursor.0 = self.clamp(row);
    }

    fn clamp(&self, row: u64) -> u64 {
        row.clamp(self.lowest(), self.highest())
    }

    fn clamp_top(&self, top: u64) -> u64 {
        let last_top = self.highest() + 1 - u64::from(self.height());
        top.clamp(self.lowest().min(last_top), last_top)
    }

    /// The view follows the cursor.
    fn settle(&mut self) {
        self.cursor.0 = self.clamp(self.cursor.0);
        let height = u64::from(self.height());
        if self.cursor.0 < self.top {
            self.top = self.cursor.0;
        } else if self.cursor.0 >= self.top + height {
            self.top = self.cursor.0 + 1 - height;
        }
        self.top = self.clamp_top(self.top);
    }

    /// The cursor row's cells as text, a column per cell.
    fn cells(&self) -> Vec<String> {
        let Some((row, _)) = self.row(self.cursor.0) else {
            return Vec::new();
        };
        let mut cells = Vec::new();
        for run in &row.runs {
            for _ in 0..run.count {
                cells.push(run.cell.grapheme.clone());
            }
        }
        cells
    }

    fn first_text(&self) -> u16 {
        let cells = self.cells();
        let at = cells.iter().position(|g| !g.trim().is_empty());
        u16::try_from(at.unwrap_or(0)).unwrap_or(0)
    }

    fn last_text(&self) -> u16 {
        let cells = self.cells();
        let at = cells.iter().rposition(|g| !g.trim().is_empty());
        u16::try_from(at.unwrap_or(0)).unwrap_or(0)
    }

    /// The history page to read next: the selection's rows, then the
    /// view's and a page above it, not held, unless one is being read.
    pub fn wants(&mut self) -> Option<(u64, RowId, u16)> {
        if self.closed || self.asking.is_some() {
            return None;
        }
        let screen_top = self.screen_top();
        let selected = self.selecting.map_or(0..0, |(_, at)| {
            at.0.min(self.cursor.0).max(self.first)..at.0.max(self.cursor.0).min(screen_top)
        });
        let want_from = self
            .top
            .saturating_sub(u64::from(PAGE_ROWS))
            .max(self.first);
        let shown_to = (self.top + u64::from(self.height())).min(screen_top);
        let missing = selected
            .chain(want_from..shown_to)
            .find(|id| self.row(*id).is_none())?;
        // To the next row held, at most a page.
        let end = (missing..screen_top)
            .take(usize::from(PAGE_ROWS))
            .find(|id| self.row(*id).is_some())
            .unwrap_or_else(|| (missing + u64::from(PAGE_ROWS)).min(screen_top));
        let count = u16::try_from(end - missing).unwrap_or(PAGE_ROWS);
        self.asking = Some(missing);
        Some((self.frozen.history.generation, RowId(missing), count.max(1)))
    }

    /// History rows read, or why not.
    pub fn took(&mut self, read: Result<TermRows, RowsRefused>) {
        self.asking = None;
        match read {
            Ok(page) if page.generation == self.frozen.history.generation => {
                if !page.rows.is_empty() {
                    self.pages.insert(
                        page.from.0,
                        Page {
                            rows: page.rows,
                            styles: page.styles,
                        },
                    );
                }
            }
            Ok(_) | Err(RowsRefused::Stale(_)) => self.renumbered(),
            Err(RowsRefused::Outside(history)) => {
                if history.generation == self.frozen.history.generation {
                    self.pruned(history.first.0);
                } else {
                    self.renumbered();
                }
            }
            Err(RowsRefused::Unavailable(why)) => {
                self.closed = true;
                self.said = Some(format!("No more history: {why}."));
            }
        }
        self.settle();
    }

    /// The live screen as it is now: the rows it moved on are counted; the
    /// history it no longer keeps is said.
    pub fn live(&mut self, screen: &TermSnapshot) {
        let history = screen.history;
        if history.generation != self.frozen.history.generation {
            if !self.closed {
                self.renumbered();
            }
            return;
        }
        self.newer = history.top.0.saturating_sub(self.screen_top());
        if history.first.0 > self.first {
            self.pruned(history.first.0);
        }
    }

    /// Rows older than `first` are no longer kept: held ones stay.
    fn pruned(&mut self, first: u64) {
        self.first = first;
        if self.top < self.lowest() || self.cursor.0 < self.lowest() {
            self.said =
                Some("Older lines were dropped: the view moved to the oldest kept.".to_owned());
        }
        self.settle();
    }

    /// The history was numbered again (a resize, a reset, another
    /// engine): what is held stays, no more is read.
    fn renumbered(&mut self) {
        self.closed = true;
        self.said = Some(
            "The terminal was resized or reset: history beyond what shows can no longer be read."
                .to_owned(),
        );
    }
}

/// How a word motion goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    /// To the next word's start.
    Next,
    /// To this or the next word's end.
    End,
    /// To this or the last word's start.
    Back,
}

/// The columns `from..to` of every row, one line each: a character cut by
/// an edge is a blank, so the block keeps its shape; trailing blanks go.
fn block(rows: &[&Row], (from, to): (u16, u16)) -> String {
    let mut lines = Vec::new();
    for row in rows {
        let mut line = String::new();
        let mut col = 0u16;
        for run in &row.runs {
            let width = u16::try_from(run.cell.width.columns()).unwrap_or(1);
            for _ in 0..run.count {
                let end = col.saturating_add(width);
                if run.cell.width != CellWidth::WrapPad && col < to && end > from {
                    if col >= from && end <= to {
                        line.push_str(if run.cell.grapheme.is_empty() {
                            " "
                        } else {
                            &run.cell.grapheme
                        });
                    } else {
                        // Cut by an edge: its columns inside, blank.
                        let inside = end.min(to) - col.max(from);
                        line.extend(std::iter::repeat_n(' ', usize::from(inside)));
                    }
                }
                col = end;
            }
        }
        lines.push(line.trim_end().to_owned());
    }
    lines.join("\n")
}

/// The text of `rows`, every line whole, wraps joined.
#[must_use]
pub fn all_text(rows: &[&Row]) -> String {
    let span = Span {
        anchor: Point {
            row: RowId(0),
            col: 0,
        },
        head: Point {
            row: RowId(rows.len().saturating_sub(1) as u64),
            col: u16::MAX,
        },
    };
    selection::text(&span, rows)
}
