//! `VtEngine` over libghostty-vt: the only terminal state machine (design
//! §5, route A). The host decides everything about a cell here (grapheme
//! clusters, widths, styles), so every client draws the same screen.
//!
//! Frames: the engine keeps the visible screen as [`Row`]s and, per row,
//! the frame in which it last changed. A receiver at any frame since the
//! last *cut* (a resize, or a renumbering of the style table) gets exactly
//! the rows that changed after its frame; an older receiver gets a
//! snapshot. Memory stays constant however far a receiver falls behind.
//!
//! History: the engine keeps the primary screen's scrollback, up to
//! [`Config::scrollback`] bytes, and numbers its rows exactly (Ghostty
//! counts what it prunes; see the vendored patch). Frames say where
//! history is ([`History`]); pages of it are read on request
//! ([`VtEngine::rows`]) by scrolling the viewport there and back within one
//! call, after the live screen was taken in.
//!
//! Not carried (yet): the palette and default colors (clients draw indexed
//! colors with their own theme), and images (P7).

use std::collections::{BTreeSet, HashMap};

use core_ports::VtEngine;
use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    Cell, CellWidth, ChangedRow, Color, Cursor, CursorShape, History, Link, MAX_PAGE_ROWS, MAX_URI,
    PAGE_ROW_BYTES, Row, RowId, RowsRefused, Run, Style, StyleEntry, TermDiff, TermFrame,
    TermModes, TermRows, TermSnapshot, Underline,
};
use libghostty_vt::render::{CellIterator, CursorVisualStyle, Dirty, RowIteration, RowIterator};
use libghostty_vt::screen::{CellContentTag, CellWide, Screen};
use libghostty_vt::style::{self as gstyle, StyleColor};
use libghostty_vt::terminal::{Mode, Options, Point, PointCoordinate, ScrollViewport};
use libghostty_vt::{RenderState, Terminal};

/// The style table is renumbered once it holds this many styles, so it
/// cannot grow without bound under a program that keeps inventing colors.
const COMPACT_AT: usize = 4096;

/// What a repaint is preceded by: CAN ends any sequence the output before
/// left open; then the primary screen is erased in place, with an erase
/// that never pushes it into history (an erase of the whole display does
/// when the cursor sits on a shell's prompt).
const BEFORE_REPAINT: &[u8] = b"\x18\x1b[?1049l\x1b[H\x1b[J";

/// How an engine keeps history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// The most bytes of history kept; the oldest rows go first.
    pub scrollback: usize,
    /// The engine's first history generation: unique to it, so that rows
    /// numbered by another engine for the same terminal never pass for its
    /// own.
    pub generation: u64,
}

impl Config {
    /// [`DEFAULT_SCROLLBACK`], from generation 0.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            scrollback: DEFAULT_SCROLLBACK,
            generation: 0,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

/// History kept unless configured otherwise: about 9,000 rows of 110
/// columns (Ghostty takes 8 bytes a cell).
pub const DEFAULT_SCROLLBACK: usize = 8 << 20;

/// RIS, full reset: `ESC c`. An ESC aborts whatever sequence was in
/// progress, so these two bytes are a reset wherever they appear.
const RIS: &[u8] = b"\x1bc";
const ESC: u8 = 0x1b;

/// What libghostty can fail with here is running out of memory or a bug
/// in the binding; neither leaves a screen worth drawing.
const GHOSTTY: &str = "libghostty-vt failed (out of memory?)";

const DEFAULT_STYLE: Style = Style {
    fg: Color::Default,
    bg: Color::Default,
    underline_color: Color::Default,
    underline: Underline::None,
    attrs: 0,
};

/// Style ↔ ID, ID 0 being the default style. IDs never change meaning
/// until the table is renumbered, which cuts the frame history.
#[derive(Debug)]
struct StyleTable {
    ids: HashMap<Style, StyleId>,
    styles: Vec<Style>,
}

impl StyleTable {
    fn new() -> Self {
        Self {
            ids: HashMap::from([(DEFAULT_STYLE, StyleId(0))]),
            styles: vec![DEFAULT_STYLE],
        }
    }

    /// Past `u16::MAX` styles (only on a screen of more cells than that,
    /// each styled differently) the default style stands in.
    fn intern(&mut self, style: Style) -> StyleId {
        if let Some(id) = self.ids.get(&style) {
            return *id;
        }
        let Ok(id) = u16::try_from(self.styles.len()) else {
            return StyleId(0);
        };
        self.ids.insert(style, StyleId(id));
        self.styles.push(style);
        StyleId(id)
    }

    fn entries(&self, ids: BTreeSet<StyleId>) -> Vec<StyleEntry> {
        ids.into_iter()
            .map(|id| StyleEntry {
                id,
                style: self.styles[usize::from(id.0)],
            })
            .collect()
    }
}

fn color(color: StyleColor) -> Color {
    match color {
        StyleColor::None => Color::Default,
        StyleColor::Palette(index) => Color::Indexed(index.0),
        StyleColor::Rgb(rgb) => Color::Rgb([rgb.r, rgb.g, rgb.b]),
    }
}

fn style(style: &gstyle::Style) -> Style {
    let mut attrs = 0;
    for (on, bit) in [
        (style.bold, Style::BOLD),
        (style.faint, Style::FAINT),
        (style.italic, Style::ITALIC),
        (style.blink, Style::BLINK),
        (style.inverse, Style::INVERSE),
        (style.invisible, Style::INVISIBLE),
        (style.strikethrough, Style::STRIKETHROUGH),
        (style.overline, Style::OVERLINE),
    ] {
        if on {
            attrs |= bit;
        }
    }
    Style {
        fg: color(style.fg_color),
        bg: color(style.bg_color),
        underline_color: color(style.underline_color),
        underline: match style.underline {
            gstyle::Underline::None => Underline::None,
            gstyle::Underline::Double => Underline::Double,
            gstyle::Underline::Curly => Underline::Curly,
            gstyle::Underline::Dotted => Underline::Dotted,
            gstyle::Underline::Dashed => Underline::Dashed,
            // Single, or a kind added upstream: still an underline.
            _ => Underline::Single,
        },
        attrs,
    }
}

/// One render-state cell as read, before layout.
struct RawCell {
    wide: CellWide,
    grapheme: String,
    style: StyleId,
    link: Option<String>,
}

/// The target of the hyperlink at viewport cell `(x, y)`, unless it is
/// longer than [`MAX_URI`].
fn link_at(terminal: &Terminal<'static, 'static>, x: u16, y: u16) -> Option<String> {
    let cell = terminal
        .grid_ref(Point::Viewport(PointCoordinate { x, y: u32::from(y) }))
        .expect(GHOSTTY);
    let mut buf = [0; MAX_URI];
    let len = cell.hyperlink_uri(&mut buf).ok()?;
    let uri = std::str::from_utf8(&buf[..len]).ok()?;
    (!uri.is_empty()).then(|| uri.to_owned())
}

/// One row of the render state as cells covering exactly `cols` columns, a
/// wide cell covering two. A wide character is drawn only with its spacer
/// right after it; anything else in its place is blank. The alternate
/// screen does not reflow, so resizing it cuts wide characters at the
/// right edge and leaves halves behind when it widens again.
fn render_row(
    terminal: &Terminal<'static, 'static>,
    (row, y): (&RowIteration<'static, '_>, u16),
    cols: u16,
    cells: &mut CellIterator<'static>,
    styles: &mut StyleTable,
    read: &mut Vec<RawCell>,
) -> Row {
    read.clear();
    let mut iteration = cells.update(row).expect(GHOSTTY);
    while let Some(cell) = iteration.next() {
        let raw = cell.raw_cell().expect(GHOSTTY);
        let x = u16::try_from(read.len()).expect("a row of at most MAX_DIM cells");
        let link = if raw.has_hyperlink().expect(GHOSTTY) {
            link_at(terminal, x, y)
        } else {
            None
        };
        let mut grapheme = String::new();
        if raw.has_text().expect(GHOSTTY) {
            cell.graphemes_utf8(&mut grapheme).expect(GHOSTTY);
        }
        let mut look = if cell.has_styling().expect(GHOSTTY) {
            style(&cell.style().expect(GHOSTTY))
        } else {
            DEFAULT_STYLE
        };
        // Erased cells keep only a background, stored in the cell itself.
        match raw.content_tag().expect(GHOSTTY) {
            CellContentTag::BgColorPalette => {
                look.bg = Color::Indexed(raw.bg_color_palette().expect(GHOSTTY).0);
            }
            CellContentTag::BgColorRgb => {
                let rgb = raw.bg_color_rgb().expect(GHOSTTY);
                look.bg = Color::Rgb([rgb.r, rgb.g, rgb.b]);
            }
            CellContentTag::Codepoint | CellContentTag::CodepointGrapheme => {}
        }
        read.push(RawCell {
            wide: raw.wide().expect(GHOSTTY),
            grapheme,
            style: styles.intern(look),
            link,
        });
    }
    assert_eq!(
        read.len(),
        usize::from(cols),
        "render state row of another width"
    );

    let mut runs: Vec<Run> = Vec::new();
    let mut links: Vec<Link> = Vec::new();
    let mut at = 0;
    while at < read.len() {
        let cell = &read[at];
        let paired = cell.wide == CellWide::Wide
            && read
                .get(at + 1)
                .is_some_and(|next| next.wide == CellWide::SpacerTail);
        let cell = match (paired, cell.wide) {
            (true, _) => Cell {
                grapheme: cell.grapheme.clone(),
                width: CellWidth::Wide,
                style: cell.style,
            },
            (false, CellWide::Narrow) => Cell {
                grapheme: cell.grapheme.clone(),
                width: CellWidth::Narrow,
                style: cell.style,
            },
            (false, CellWide::SpacerHead) => Cell {
                grapheme: String::new(),
                width: CellWidth::WrapPad,
                style: cell.style,
            },
            // A spacer, or half a wide character.
            (false, _) => Cell {
                grapheme: String::new(),
                width: CellWidth::Narrow,
                style: cell.style,
            },
        };
        let link = read[at].link.as_ref();
        let from = u16::try_from(at).expect("a row of at most MAX_DIM cells");
        at += cell.width.columns();
        let to = u16::try_from(at.min(read.len())).expect("a row of at most MAX_DIM cells");
        match (links.last_mut(), link) {
            (Some(last), Some(uri)) if last.to == from && last.uri == *uri => last.to = to,
            (_, Some(uri)) => links.push(Link {
                from,
                to,
                uri: uri.clone(),
            }),
            (_, None) => {}
        }
        match runs.last_mut() {
            Some(run) if run.cell == cell => run.count += 1,
            _ => runs.push(Run { cell, count: 1 }),
        }
    }
    Row {
        runs,
        wrapped: row
            .raw_row()
            .and_then(libghostty_vt::screen::Row::is_wrapped)
            .expect(GHOSTTY),
        links,
    }
}

/// About how many bytes `row` takes on the wire.
fn row_bytes(row: &Row) -> usize {
    let runs: usize = row.runs.iter().map(|r| r.cell.grapheme.len() + 8).sum();
    let links: usize = row.links.iter().map(|l| l.uri.len() + 8).sum();
    runs + links + 4
}

/// libghostty-vt behind [`VtEngine`].
pub struct GhosttyEngine {
    term_id: TermId,
    terminal: Terminal<'static, 'static>,
    render: RenderState<'static>,
    row_iter: RowIterator<'static>,
    cell_iter: CellIterator<'static>,
    styles: StyleTable,
    /// Scratch space for [`render_row`].
    read: Vec<RawCell>,
    cols: u16,
    rows: u16,
    lines: Vec<Row>,
    /// The frame in which each line last changed.
    changed_at: Vec<u64>,
    cursor: Cursor,
    modes: TermModes,
    frame_no: u64,
    /// Receivers before this frame need a snapshot.
    cut_at: u64,
    /// The last byte fed was ESC: a `c` next completes a reset.
    pending_esc: bool,
    /// Frames are wanted: lines are kept up with every feed.
    watched: bool,
    history: History,
    /// Ghostty's history revision when `history` was last read.
    revision: u64,
}

impl std::fmt::Debug for GhosttyEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GhosttyEngine")
            .field("term_id", &self.term_id)
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("frame_no", &self.frame_no)
            .finish_non_exhaustive()
    }
}

impl GhosttyEngine {
    /// A blank screen; sizes below 1 are taken as 1.
    ///
    /// # Panics
    /// When libghostty-vt cannot allocate the terminal.
    #[must_use]
    pub fn new(term_id: TermId, cols: u16, rows: u16, config: Config) -> Self {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let terminal = Terminal::new(Options {
            cols,
            rows,
            max_scrollback: config.scrollback,
        })
        .expect(GHOSTTY);
        let revision = terminal.primary_history().expect(GHOSTTY).revision;
        let mut engine = Self {
            term_id,
            terminal,
            render: RenderState::new().expect(GHOSTTY),
            row_iter: RowIterator::new().expect(GHOSTTY),
            cell_iter: CellIterator::new().expect(GHOSTTY),
            styles: StyleTable::new(),
            read: Vec::new(),
            cols,
            rows,
            lines: Vec::new(),
            changed_at: Vec::new(),
            cursor: Cursor {
                col: 0,
                row: 0,
                visible: true,
                blinking: false,
                shape: CursorShape::Block,
            },
            modes: TermModes {
                bits: 0,
                kitty_keyboard: 0,
            },
            frame_no: 0,
            cut_at: 0,
            pending_esc: false,
            watched: true,
            history: History {
                generation: config.generation,
                first: RowId(0),
                top: RowId(0),
            },
            revision,
        };
        engine.cluster_graphemes();
        engine.rebuild();
        engine
    }

    /// herdr's terminals treat a grapheme cluster as one character (mode
    /// 2027, Ghostty's default) and come back to it after a full reset,
    /// where libghostty-vt's own default is off. Widths must match
    /// herdr's, or the screen tears.
    fn cluster_graphemes(&mut self) {
        self.terminal
            .set_mode(Mode::GRAPHEME_CLUSTER, true)
            .expect(GHOSTTY);
    }

    /// Writes to the terminal, restoring herdr's defaults after each reset.
    fn write(&mut self, input: &[u8]) {
        let Some(&last) = input.last() else { return };
        let mut bytes = input;
        if self.pending_esc && bytes.first() == Some(&b'c') {
            self.terminal.vt_write(&bytes[..1]);
            self.cluster_graphemes();
            bytes = &bytes[1..];
        }
        while let Some(at) = bytes.windows(RIS.len()).position(|w| w == RIS) {
            let (through_reset, after) = bytes.split_at(at + RIS.len());
            self.terminal.vt_write(through_reset);
            self.cluster_graphemes();
            bytes = after;
        }
        self.terminal.vt_write(bytes);
        self.pending_esc = last == ESC;
    }

    /// Renders every line again from a fresh style table, outside any
    /// frame: callers advance the frame and cut the history.
    fn rebuild(&mut self) {
        self.styles = StyleTable::new();
        self.lines = vec![Row::default(); usize::from(self.rows)];
        self.changed_at = vec![self.frame_no; usize::from(self.rows)];
        self.scan(true);
    }

    /// Takes in what the terminal changed: updates the lines (every one
    /// with `all`, else the dirty ones), cursor and modes. Returns the
    /// lines that differ now, and whether anything else did.
    fn scan(&mut self, all: bool) -> (Vec<usize>, bool) {
        let snapshot = self.render.update(&self.terminal).expect(GHOSTTY);
        let all = all || snapshot.dirty().expect(GHOSTTY) == Dirty::Full;
        let mut changed = Vec::new();
        let mut rows = self.row_iter.update(&snapshot).expect(GHOSTTY);
        let mut index = 0;
        while let Some(row) = rows.next() {
            if all || row.dirty().expect(GHOSTTY) {
                let y = u16::try_from(index).expect("at most MAX_DIM rows");
                let line = render_row(
                    &self.terminal,
                    (row, y),
                    self.cols,
                    &mut self.cell_iter,
                    &mut self.styles,
                    &mut self.read,
                );
                if self.lines[index] != line {
                    self.lines[index] = line;
                    changed.push(index);
                }
                row.set_dirty(false).expect(GHOSTTY);
            }
            index += 1;
        }
        assert_eq!(index, usize::from(self.rows), "render state lost rows");
        let cursor = match snapshot.cursor_viewport().expect(GHOSTTY) {
            Some(at) => Cursor {
                col: at.x,
                row: at.y,
                visible: snapshot.cursor_visible().expect(GHOSTTY),
                blinking: snapshot.cursor_blinking().expect(GHOSTTY),
                shape: match snapshot.cursor_visual_style().expect(GHOSTTY) {
                    CursorVisualStyle::Bar => CursorShape::Bar,
                    CursorVisualStyle::Underline => CursorShape::Underline,
                    CursorVisualStyle::BlockHollow => CursorShape::BlockHollow,
                    _ => CursorShape::Block,
                },
            },
            None => Cursor {
                col: 0,
                row: 0,
                visible: false,
                blinking: false,
                shape: CursorShape::Block,
            },
        };
        snapshot.set_dirty(Dirty::Clean).expect(GHOSTTY);
        let modes = self.read_modes();
        let other = cursor != self.cursor || modes != self.modes;
        self.cursor = cursor;
        self.modes = modes;
        let moved = self.read_history();
        (changed, other || moved)
    }

    /// Takes in where history is now: true if it moved. Rows renumbered
    /// (Ghostty's revision moved) start a new generation.
    fn read_history(&mut self) -> bool {
        let now = self.terminal.primary_history().expect(GHOSTTY);
        let mut generation = self.history.generation;
        if now.revision != self.revision {
            self.revision = now.revision;
            generation = generation.wrapping_add(1);
        }
        let history = History {
            generation,
            first: RowId(now.pruned_rows),
            top: RowId(now.pruned_rows + now.scrollback_rows),
        };
        let moved = history != self.history;
        self.history = history;
        moved
    }

    /// Takes in what output changed, as frames.
    fn take_in(&mut self) {
        let (changed, other) = self.scan(false);
        if changed.is_empty() && !other {
            return;
        }
        if self.styles.styles.len() > COMPACT_AT {
            // Renumbering changes what IDs mean: a cut, like a resize.
            self.rebuild();
            self.cut();
            return;
        }
        self.frame_no += 1;
        for index in changed {
            self.changed_at[index] = self.frame_no;
        }
    }

    /// Up to `want` rows of history from `from`, read by scrolling the
    /// viewport there, within one page's bytes.
    fn read_rows(&mut self, from: RowId, want: usize) -> TermRows {
        let first = self.history.first;
        let mut styles = StyleTable::new();
        let mut rows: Vec<Row> = Vec::with_capacity(want);
        let mut bytes = 0;
        while rows.len() < want && bytes < PAGE_ROW_BYTES {
            let at = from.0 + rows.len() as u64;
            let offset = usize::try_from(at - first.0).expect("history fits in memory");
            self.terminal.scroll_viewport(ScrollViewport::Row(offset));
            let snapshot = self.render.update(&self.terminal).expect(GHOSTTY);
            let mut lines = self.row_iter.update(&snapshot).expect(GHOSTTY);
            let mut y = 0;
            while let Some(row) = lines.next() {
                if rows.len() == want || bytes >= PAGE_ROW_BYTES {
                    break;
                }
                let line = render_row(
                    &self.terminal,
                    (row, y),
                    self.cols,
                    &mut self.cell_iter,
                    &mut styles,
                    &mut self.read,
                );
                bytes += row_bytes(&line);
                rows.push(line);
                y += 1;
            }
        }
        self.terminal.scroll_viewport(ScrollViewport::Bottom);
        TermRows {
            generation: self.history.generation,
            from,
            styles: styles.entries(Self::style_ids(&rows)),
            rows,
        }
    }

    /// Starts a frame in which every line counts as changed and older
    /// receivers need a snapshot.
    fn cut(&mut self) {
        self.frame_no += 1;
        self.changed_at.fill(self.frame_no);
        self.cut_at = self.frame_no;
    }

    fn read_modes(&self) -> TermModes {
        let mut bits = 0;
        for (mode, bit) in [
            (Mode::DECCKM, TermModes::APP_CURSOR_KEYS),
            (Mode::KEYPAD_KEYS, TermModes::APP_KEYPAD),
            (Mode::BRACKETED_PASTE, TermModes::BRACKETED_PASTE),
            (Mode::FOCUS_EVENT, TermModes::FOCUS_EVENTS),
            (Mode::X10_MOUSE, TermModes::MOUSE_X10),
            (Mode::NORMAL_MOUSE, TermModes::MOUSE_NORMAL),
            (Mode::BUTTON_MOUSE, TermModes::MOUSE_BUTTON),
            (Mode::ANY_MOUSE, TermModes::MOUSE_ANY),
            (Mode::SGR_MOUSE, TermModes::MOUSE_SGR),
            (Mode::ALT_SCROLL, TermModes::ALT_SCROLL),
        ] {
            if self.terminal.mode(mode).expect(GHOSTTY) {
                bits |= bit;
            }
        }
        if self.terminal.active_screen().expect(GHOSTTY) == Screen::Alternate {
            bits |= TermModes::ALT_SCREEN;
        }
        TermModes {
            bits,
            kitty_keyboard: self.terminal.kitty_keyboard_flags().expect(GHOSTTY).bits(),
        }
    }

    fn style_ids<'r>(rows: impl IntoIterator<Item = &'r Row>) -> BTreeSet<StyleId> {
        rows.into_iter()
            .flat_map(|row| row.runs.iter().map(|run| run.cell.style))
            .collect()
    }
}

impl VtEngine for GhosttyEngine {
    fn feed(&mut self, bytes: &[u8]) {
        self.write(bytes);
        if self.watched {
            self.take_in();
        }
    }

    fn repaint(&mut self, bytes: &[u8]) {
        self.write(BEFORE_REPAINT);
        self.feed(bytes);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        self.terminal.resize(cols, rows, 1, 1).expect(GHOSTTY);
        self.cols = cols;
        self.rows = rows;
        if self.watched {
            self.rebuild();
            self.cut();
        }
    }

    fn watch(&mut self, watched: bool) {
        if watched && !self.watched {
            self.watched = true;
            self.rebuild();
            self.cut();
        }
        self.watched = watched;
    }

    fn frame_no(&self) -> u64 {
        self.frame_no
    }

    fn snapshot(&mut self) -> TermSnapshot {
        assert!(self.watched, "a frame of an engine nobody watches");
        TermSnapshot {
            term_id: self.term_id,
            frame_no: self.frame_no,
            cols: self.cols,
            rows: self.rows,
            cursor: self.cursor,
            modes: self.modes,
            history: self.history,
            styles: self.styles.entries(Self::style_ids(&self.lines)),
            lines: self.lines.clone(),
            images: Vec::new(),
        }
    }

    fn frame_since(&mut self, sent: u64) -> Option<TermFrame> {
        assert!(self.watched, "a frame of an engine nobody watches");
        if sent == self.frame_no {
            return None;
        }
        if sent < self.cut_at || sent > self.frame_no {
            return Some(TermFrame::Snapshot(self.snapshot()));
        }
        let changed: Vec<ChangedRow> = (0..self.rows)
            .filter(|r| self.changed_at[usize::from(*r)] > sent)
            .map(|index| ChangedRow {
                index,
                row: self.lines[usize::from(index)].clone(),
            })
            .collect();
        // Every style the changed rows use: the receiver accepts a known
        // style again, and which ones it learned since `sent` depends on
        // the frames it was sent.
        let styles = self
            .styles
            .entries(Self::style_ids(changed.iter().map(|c| &c.row)));
        Some(TermFrame::Diff(TermDiff {
            term_id: self.term_id,
            base_frame: sent,
            frame_no: self.frame_no,
            cursor: self.cursor,
            modes: self.modes,
            history: self.history,
            styles,
            changed,
            images: None,
        }))
    }

    fn rows(&mut self, generation: u64, from: RowId, count: u16) -> Result<TermRows, RowsRefused> {
        if self.terminal.active_screen().expect(GHOSTTY) == Screen::Alternate {
            return Err(RowsRefused::Unavailable(
                "the alternate screen is shown".to_owned(),
            ));
        }
        // The live screen first, so the viewport moves over nothing pending.
        if self.watched {
            self.take_in();
        } else {
            self.read_history();
        }
        let history = self.history;
        if generation != history.generation {
            return Err(RowsRefused::Stale(history));
        }
        if from < history.first || from >= history.top {
            return Err(RowsRefused::Outside(history));
        }
        let left = usize::try_from(history.top.0 - from.0).unwrap_or(usize::MAX);
        let want = usize::from(count.clamp(1, MAX_PAGE_ROWS)).min(left);
        let rows = self.read_rows(from, want);
        // Back at the live screen, which now reads as all changed: taking it
        // in again finds what differs, which is nothing.
        if self.watched {
            self.take_in();
        }
        Ok(rows)
    }
}
