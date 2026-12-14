//! Terminal reducer (design §2, §5). A snapshot always applies; a diff applies
//! only on top of exactly its base frame. Frames that are internally
//! inconsistent are rejected outright instead of being drawn half-way. The
//! parts of a snapshot sent in several are held until it comes, and drawn
//! only with it.

use std::collections::BTreeMap;

use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    CellPx, Cursor, History, ImageDraw, MAX_CELL_TEXT, MAX_DIM, MAX_IMAGE_DRAWS, MAX_URI, Row,
    Style, StyleEntry, TermDiff, TermFrame, TermLines, TermModes, TermSnapshot,
};

/// The authoritative screen as last received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub term_id: TermId,
    pub frame_no: u64,
    pub cols: u16,
    pub rows: u16,
    pub cursor: Cursor,
    pub modes: TermModes,
    /// Where the rows that scrolled off are.
    pub history: History,
    pub styles: BTreeMap<StyleId, Style>,
    pub lines: Vec<Row>,
    pub cell_px: CellPx,
    pub images: Vec<ImageDraw>,
}

/// Terminal state on the receiving side: nothing until the first snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Terminal {
    screen: Option<Screen>,
    /// The parts of a snapshot come so far.
    held: Option<TermLines>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermOutcome {
    Applied,
    /// Part of a snapshot, held until the rest comes; nothing changed.
    Held,
    /// The diff does not start at the local frame; it was dropped. Ask for a
    /// snapshot.
    NeedSnapshot,
    /// The frame contradicts itself or the terminal it targets; it was
    /// dropped. Ask for a snapshot and report the reason.
    Rejected(&'static str),
}

impl Terminal {
    #[must_use]
    pub fn screen(&self) -> Option<&Screen> {
        self.screen.as_ref()
    }

    #[must_use]
    pub fn apply(mut self, frame: TermFrame) -> (Self, TermOutcome) {
        match frame {
            TermFrame::Snapshot(mut snapshot) => {
                // Its parts come first; a part of another is dropped.
                if let Some(held) = self.held.take()
                    && (held.term_id, held.frame_no) == (snapshot.term_id, snapshot.frame_no)
                {
                    let mut lines = held.lines;
                    lines.append(&mut snapshot.lines);
                    snapshot.lines = lines;
                    let mut styles = held.styles;
                    styles.append(&mut snapshot.styles);
                    snapshot.styles = styles;
                }
                match validate_snapshot(snapshot) {
                    Ok(screen) => {
                        self.screen = Some(screen);
                        (self, TermOutcome::Applied)
                    }
                    Err(why) => (self, TermOutcome::Rejected(why)),
                }
            }
            TermFrame::Lines(part) => self.hold(part),
            TermFrame::Diff(diff) => self.apply_diff(diff),
        }
    }

    /// Keeps a part of a snapshot with the parts of it before, or in place
    /// of those of another.
    fn hold(mut self, mut part: TermLines) -> (Self, TermOutcome) {
        match &mut self.held {
            Some(held) if (held.term_id, held.frame_no) == (part.term_id, part.frame_no) => {
                held.lines.append(&mut part.lines);
                held.styles.append(&mut part.styles);
            }
            _ => self.held = Some(part),
        }
        if self
            .held
            .as_ref()
            .is_some_and(|held| held.lines.len() > usize::from(MAX_DIM))
        {
            self.held = None;
            return (
                self,
                TermOutcome::Rejected("parts of more rows than a screen"),
            );
        }
        (self, TermOutcome::Held)
    }

    fn apply_diff(self, diff: TermDiff) -> (Self, TermOutcome) {
        let Some(screen) = &self.screen else {
            return (self, TermOutcome::NeedSnapshot);
        };
        if diff.term_id != screen.term_id {
            return (self, TermOutcome::Rejected("diff for another terminal"));
        }
        if diff.base_frame != screen.frame_no {
            return (self, TermOutcome::NeedSnapshot);
        }
        if diff.frame_no <= diff.base_frame {
            return (
                self,
                TermOutcome::Rejected("diff does not advance the frame"),
            );
        }
        let mut next = screen.clone();
        if let Err(why) = add_styles(&mut next.styles, diff.styles) {
            return (self, TermOutcome::Rejected(why));
        }
        for changed in diff.changed {
            if changed.index >= next.rows {
                return (
                    self,
                    TermOutcome::Rejected("changed row outside the screen"),
                );
            }
            if let Err(why) = check_row(&changed.row, next.cols, &next.styles) {
                return (self, TermOutcome::Rejected(why));
            }
            next.lines[usize::from(changed.index)] = changed.row;
        }
        if let Err(why) = check_cursor(diff.cursor, next.cols, next.rows) {
            return (self, TermOutcome::Rejected(why));
        }
        if let Err(why) = check_history(diff.history) {
            return (self, TermOutcome::Rejected(why));
        }
        next.frame_no = diff.frame_no;
        next.cursor = diff.cursor;
        next.modes = diff.modes;
        next.history = diff.history;
        if let Some(images) = diff.images {
            if let Err(why) = check_images(&images) {
                return (self, TermOutcome::Rejected(why));
            }
            next.images = images;
        }
        let held = self.held;
        (
            Self {
                screen: Some(next),
                held,
            },
            TermOutcome::Applied,
        )
    }
}

fn validate_snapshot(s: TermSnapshot) -> Result<Screen, &'static str> {
    if s.cols == 0 || s.rows == 0 {
        return Err("empty screen");
    }
    if s.lines.len() != usize::from(s.rows) {
        return Err("line count differs from rows");
    }
    let mut styles = BTreeMap::new();
    add_styles(&mut styles, s.styles)?;
    for row in &s.lines {
        check_row(row, s.cols, &styles)?;
    }
    check_cursor(s.cursor, s.cols, s.rows)?;
    check_history(s.history)?;
    if s.cell_px.width == 0 || s.cell_px.height == 0 {
        return Err("cells without a size");
    }
    check_images(&s.images)?;
    Ok(Screen {
        term_id: s.term_id,
        frame_no: s.frame_no,
        cols: s.cols,
        rows: s.rows,
        cursor: s.cursor,
        modes: s.modes,
        history: s.history,
        styles,
        lines: s.lines,
        cell_px: s.cell_px,
        images: s.images,
    })
}

/// A window's images: within [`MAX_IMAGE_DRAWS`], each drawable.
pub(crate) fn check_images(images: &[ImageDraw]) -> Result<(), &'static str> {
    if images.len() > MAX_IMAGE_DRAWS {
        return Err("too many images");
    }
    if !images.iter().all(ImageDraw::is_valid) {
        return Err("an image drawn from outside itself");
    }
    Ok(())
}

/// Style IDs are immutable once defined: redefining one differently would
/// silently restyle cells drawn earlier.
pub(crate) fn add_styles(
    table: &mut BTreeMap<StyleId, Style>,
    entries: Vec<StyleEntry>,
) -> Result<(), &'static str> {
    for StyleEntry { id, style } in entries {
        match table.get(&id) {
            Some(existing) if *existing != style => return Err("style redefined"),
            _ => {
                table.insert(id, style);
            }
        }
    }
    Ok(())
}

pub(crate) fn check_row(
    row: &Row,
    cols: u16,
    styles: &BTreeMap<StyleId, Style>,
) -> Result<(), &'static str> {
    if row.columns() != usize::from(cols) {
        return Err("row width differs from cols");
    }
    if row.runs.iter().any(|run| run.count == 0) {
        return Err("empty run");
    }
    if row
        .runs
        .iter()
        .any(|run| run.cell.grapheme.len() > MAX_CELL_TEXT)
    {
        return Err("a cell's text too long");
    }
    if row
        .runs
        .iter()
        .any(|run| !styles.contains_key(&run.cell.style))
    {
        return Err("unknown style");
    }
    // Links go left to right, apart, within the row.
    let mut end = 0;
    for link in &row.links {
        if link.from < end || link.from >= link.to || link.to > cols {
            return Err("link outside the row or over another");
        }
        if link.uri.is_empty() || link.uri.len() > MAX_URI {
            return Err("link to no address or too long a one");
        }
        end = link.to;
    }
    Ok(())
}

fn check_history(history: History) -> Result<(), &'static str> {
    if history.first > history.top {
        Err("history ends before it starts")
    } else {
        Ok(())
    }
}

fn check_cursor(cursor: Cursor, cols: u16, rows: u16) -> Result<(), &'static str> {
    if cursor.col >= cols || cursor.row >= rows {
        Err("cursor outside the screen")
    } else {
        Ok(())
    }
}
