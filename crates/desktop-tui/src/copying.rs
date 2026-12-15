//! Copy mode on a terminal's pane (round M, M7b): its screen frozen as it
//! was on entering, the history above it read in pages from the
//! terminal's engine, a cursor moved over both. Live output goes on
//! underneath and is counted, never spliced in; history pruned or
//! renumbered meanwhile is said, and what is held stays.

use std::collections::BTreeMap;

use core_schema::ids::TermId;
use core_schema::term::{Row, RowId, RowsRefused, StyleEntry, TermModes, TermRows, TermSnapshot};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
}

/// What a key did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Moved,
    Leave,
    /// Not a key of copy mode.
    Unknown,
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
        let height = i64::from(self.height());
        let half = (height / 2).max(1);
        let page = (height - 2).max(1);
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Step::Leave,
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

    /// The history page to read next: the view's rows, and a page above
    /// it, not held, unless one is being read.
    pub fn wants(&mut self) -> Option<(u64, RowId, u16)> {
        if self.closed || self.asking.is_some() {
            return None;
        }
        let want_from = self
            .top
            .saturating_sub(u64::from(PAGE_ROWS))
            .max(self.first);
        let screen_top = self.screen_top();
        let shown_to = (self.top + u64::from(self.height())).min(screen_top);
        let missing = (want_from..shown_to).find(|id| self.row(*id).is_none())?;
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
