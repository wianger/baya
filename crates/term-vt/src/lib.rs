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
//! Not carried (yet): scrollback (the stream repaints the screen),
//! hyperlinks, the palette and default colors (clients draw indexed colors
//! with their own theme), and images (P7).

use std::collections::{BTreeSet, HashMap};

use core_ports::VtEngine;
use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    Cell, CellWidth, ChangedRow, Color, Cursor, CursorShape, Row, Run, Style, StyleEntry, TermDiff,
    TermFrame, TermModes, TermSnapshot, Underline,
};
use libghostty_vt::render::{CellIterator, CursorVisualStyle, Dirty, RowIteration, RowIterator};
use libghostty_vt::screen::{CellContentTag, CellWide, Screen};
use libghostty_vt::style::{self as gstyle, StyleColor};
use libghostty_vt::terminal::{Mode, Options};
use libghostty_vt::{RenderState, Terminal};

/// The style table is renumbered once it holds this many styles, so it
/// cannot grow without bound under a program that keeps inventing colors.
const COMPACT_AT: usize = 4096;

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
}

/// One row of the render state as cells covering exactly `cols` columns, a
/// wide cell covering two. A wide character is drawn only with its spacer
/// right after it; anything else in its place is blank. The alternate
/// screen does not reflow, so resizing it cuts wide characters at the
/// right edge and leaves halves behind when it widens again.
fn render_row(
    row: &RowIteration<'static, '_>,
    cols: u16,
    cells: &mut CellIterator<'static>,
    styles: &mut StyleTable,
    read: &mut Vec<RawCell>,
) -> Row {
    read.clear();
    let mut iteration = cells.update(row).expect(GHOSTTY);
    while let Some(cell) = iteration.next() {
        let raw = cell.raw_cell().expect(GHOSTTY);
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
        });
    }
    assert_eq!(
        read.len(),
        usize::from(cols),
        "render state row of another width"
    );

    let mut runs: Vec<Run> = Vec::new();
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
            // A spacer, or half a wide character.
            (false, _) => Cell {
                grapheme: String::new(),
                width: CellWidth::Narrow,
                style: cell.style,
            },
        };
        at += cell.width.columns();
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
    }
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
    pub fn new(term_id: TermId, cols: u16, rows: u16) -> Self {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let terminal = Terminal::new(Options {
            cols,
            rows,
            max_scrollback: 0,
        })
        .expect(GHOSTTY);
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
                let line = render_row(
                    row,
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
        (changed, other)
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

    fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        self.terminal.resize(cols, rows, 1, 1).expect(GHOSTTY);
        self.cols = cols;
        self.rows = rows;
        self.rebuild();
        self.cut();
    }

    fn frame_no(&self) -> u64 {
        self.frame_no
    }

    fn snapshot(&mut self) -> TermSnapshot {
        TermSnapshot {
            term_id: self.term_id,
            frame_no: self.frame_no,
            cols: self.cols,
            rows: self.rows,
            cursor: self.cursor,
            modes: self.modes,
            styles: self.styles.entries(Self::style_ids(&self.lines)),
            lines: self.lines.clone(),
            images: Vec::new(),
        }
    }

    fn frame_since(&mut self, sent: u64) -> Option<TermFrame> {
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
            styles,
            changed,
            images: None,
        }))
    }
}
