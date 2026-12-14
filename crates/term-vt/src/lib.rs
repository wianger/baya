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
//! Images: Kitty graphics, direct medium only (the output is untrusted),
//! up to [`IMAGE_STORAGE`] per screen. Each window (the screen, a page of
//! history) carries its draw list ([`images`]); frames carry the screen's
//! when it changed, and `History::image_rev` says when history's did.
//! Placeholder cells go out blank, keeping their background.
//!
//! Not carried: the palette and default colors (clients draw indexed
//! colors with their own theme).

mod images;

use std::collections::{BTreeSet, HashMap};
use std::sync::Once;

use core_ports::{TermPixels, VtEngine};
use core_schema::ids::{ImageKey, StyleId, TermId};
use core_schema::term::{
    Cell, CellPx, CellWidth, ChangedRow, Color, Cursor, CursorShape, History, ImageDraw, Link,
    MAX_CELL_TEXT, MAX_PAGE_ROWS, MAX_URI, PAGE_ROW_BYTES, Row, RowId, RowsRefused, Run, Style,
    StyleEntry, TermDiff, TermFrame, TermModes, TermRows, TermSnapshot, Underline,
};
use libghostty_vt::kitty::graphics::PlacementIterator;
use libghostty_vt::mode::Mode;
use libghostty_vt::point::{Coordinate, Point};
use libghostty_vt::render::{
    CellIteration, CellIterator, Dirty, ImageIterator, RowIteration, RowIterator,
};
use libghostty_vt::screen::{Cell as GCell, CellContentTag, CellWide, Screen};
use libghostty_vt::style::{self as gstyle, StyleColor};
use libghostty_vt::terminal::{CursorStyle, ScrollViewport};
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
    /// Whether the pixels of images keyed are kept for
    /// [`VtEngine::captured`](core_ports::VtEngine::captured): for a host,
    /// which serves them to clients; an engine that draws its own images
    /// reads them when it needs them.
    pub capture: bool,
}

impl Config {
    /// [`DEFAULT_SCROLLBACK`], from generation 0, keeping no captures.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            scrollback: DEFAULT_SCROLLBACK,
            generation: 0,
            capture: false,
        }
    }

    /// Keeping the pixels of images keyed, as a host does.
    #[must_use]
    pub const fn capturing(mut self) -> Self {
        self.capture = true;
        self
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

/// The cell size hc reports to programs (CSI 16t answers `6;20;10`):
/// images are sized in these pixels, as the program computed them.
pub const CELL_PX: (u32, u32) = (10, 20);

/// Image storage per screen (primary, alternate). Uploads in progress
/// count against it too.
pub const IMAGE_STORAGE: u64 = 64 << 20;

/// Makes libghostty-vt ready: its PNG decoder can only be installed
/// before anything else of it is used. Every terminal of this process is
/// made after this; a test that makes one directly calls it first.
///
/// # Panics
/// When something used libghostty-vt before.
pub fn ghostty_ready() {
    static READY: Once = Once::new();
    static PNG: libghostty_vt::sys::RustPngDecoder = libghostty_vt::sys::RustPngDecoder::new();
    READY.call_once(|| {
        libghostty_vt::sys::PNG_DECODER
            .install(&PNG)
            .expect("libghostty-vt was used before term_vt::ghostty_ready");
    });
}

/// What libghostty can fail with here is running out of memory or a bug
/// in the binding; neither leaves a screen worth drawing.
const GHOSTTY: &str = "libghostty-vt failed (out of memory?)";

/// The Kitty graphics placeholder character.
const PLACEHOLDER: char = '\u{10EEEE}';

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
fn link_at(terminal: &Terminal<'static>, x: u16, y: u16) -> Option<String> {
    let cell = terminal
        .grid_ref(Point::Viewport(Coordinate { x, y: u32::from(y) }))
        .expect(GHOSTTY);
    let mut buf = [0; MAX_URI];
    let len = cell.hyperlink_uri(&mut buf).ok()?;
    let uri = std::str::from_utf8(&buf[..len]).ok()?;
    (!uri.is_empty()).then(|| uri.to_owned())
}

/// Cuts a cell's text to at most [`MAX_CELL_TEXT`] bytes, at a character:
/// the character and the first of its marks stay.
fn cut(text: &mut String) {
    if text.len() > MAX_CELL_TEXT {
        let end = (0..=MAX_CELL_TEXT)
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        text.truncate(end);
    }
}

/// What a cell shows and how.
fn text_and_look(cell: &CellIteration<'static, '_>, raw: GCell) -> (String, Style) {
    let mut grapheme = String::new();
    if raw.has_text().expect(GHOSTTY) {
        cell.graphemes_utf8(&mut grapheme).expect(GHOSTTY);
        cut(&mut grapheme);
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
    // A Kitty placeholder: the image is drawn there, over a blank cell
    // (its colors name the image, not a look).
    if grapheme.starts_with(PLACEHOLDER) {
        grapheme.clear();
        look = Style {
            bg: look.bg,
            ..DEFAULT_STYLE
        };
    }
    (grapheme, look)
}

/// One row of the render state as cells covering exactly `cols` columns, a
/// wide cell covering two. A wide character is drawn only with its spacer
/// right after it; anything else in its place is blank. The alternate
/// screen does not reflow, so resizing it cuts wide characters at the
/// right edge and leaves halves behind when it widens again.
fn render_row(
    terminal: &Terminal<'static>,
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
        let (grapheme, look) = text_and_look(cell, raw);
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
    terminal: Terminal<'static>,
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
    /// Frames are wanted: lines are kept up with every feed.
    watched: bool,
    history: History,
    /// Ghostty's history revision when `history` was last read.
    revision: u64,
    image_iter: ImageIterator<'static>,
    placement_iter: PlacementIterator<'static>,
    keys: images::Keys,
    /// The screen's images, and the frame in which they last changed.
    images: Vec<ImageDraw>,
    images_changed_at: u64,
    /// The render state's placement generation when `images` was read.
    placements_seen: Option<u64>,
    /// The primary screen's image storage generation, and history's
    /// fingerprint, when `history.image_rev` was last decided.
    storage_seen: Option<u64>,
    fingerprint: [u8; 32],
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
        ghostty_ready();
        let mut terminal = Terminal::new(cols, rows).expect(GHOSTTY);
        terminal
            .set_scrollback_max_bytes(Some(config.scrollback))
            .expect(GHOSTTY);
        // Images in the output itself only: files, temporary files and
        // shared memory would be read on the host's behalf.
        terminal
            .set_kitty_image_storage_limit(Some(IMAGE_STORAGE))
            .expect(GHOSTTY)
            .set_kitty_image_from_file_allowed(false)
            .expect(GHOSTTY)
            .set_kitty_image_temp_file_dir(None)
            .expect(GHOSTTY)
            .set_kitty_image_from_shared_mem_allowed(false)
            .expect(GHOSTTY);
        // herdr's terminals treat a grapheme cluster as one character
        // (mode 2027, Ghostty's default) and come back to it after a full
        // reset, where libghostty-vt's own default is off. Widths must
        // match herdr's, or the screen tears.
        terminal
            .set_default_mode(Mode::GRAPHEME_CLUSTER, true)
            .expect(GHOSTTY);
        terminal
            .resize(cols, rows, CELL_PX.0, CELL_PX.1)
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
            watched: true,
            history: History {
                generation: config.generation,
                first: RowId(0),
                top: RowId(0),
                image_rev: 0,
            },
            revision,
            image_iter: ImageIterator::new().expect(GHOSTTY),
            placement_iter: PlacementIterator::new().expect(GHOSTTY),
            keys: images::Keys::new(config.capture),
            images: Vec::new(),
            images_changed_at: 0,
            placements_seen: None,
            storage_seen: None,
            fingerprint: [0; 32],
        };
        engine.rebuild();
        engine
    }

    fn write(&mut self, input: &[u8]) {
        self.terminal.vt_write(input);
    }

    /// Renders every line again from a fresh style table, outside any
    /// frame: callers advance the frame and cut the history.
    fn rebuild(&mut self) {
        self.styles = StyleTable::new();
        self.lines = vec![Row::default(); usize::from(self.rows)];
        self.changed_at = vec![self.frame_no; usize::from(self.rows)];
        self.placements_seen = None;
        self.scan(true);
    }

    /// Takes in what the terminal changed: updates the lines (every one
    /// with `all`, else the dirty ones), images, cursor and modes. Returns
    /// the lines that differ now, whether the images do, and whether
    /// anything else does.
    fn scan(&mut self, all: bool) -> (Vec<usize>, bool, bool) {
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
                    CursorStyle::Bar => CursorShape::Bar,
                    CursorStyle::Underline => CursorShape::Underline,
                    CursorStyle::BlockHollow => CursorShape::BlockHollow,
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
        let placements = snapshot.image_placements_generation().expect(GHOSTTY);
        let mut imaged = false;
        if self.placements_seen != Some(placements) {
            self.placements_seen = Some(placements);
            let mut all = Vec::new();
            images::read(
                &snapshot,
                &mut self.image_iter,
                &self.terminal,
                &mut self.keys,
                (0, &mut std::collections::HashSet::new()),
                &mut all,
            );
            let now = images::finish(all, usize::from(self.rows));
            if now != self.images {
                self.images = now;
                imaged = true;
            }
        }
        snapshot.set_dirty(Dirty::Clean).expect(GHOSTTY);
        let modes = self.read_modes();
        let other = cursor != self.cursor || modes != self.modes;
        self.cursor = cursor;
        self.modes = modes;
        let moved = self.read_history();
        (changed, imaged, other || moved)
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
        // History's images can only change with the primary screen's
        // storage, which only changes while that screen is shown.
        let mut image_rev = self.history.image_rev;
        if self.terminal.active_screen().expect(GHOSTTY) == Screen::Primary {
            let storage = self
                .terminal
                .kitty_graphics()
                .expect(GHOSTTY)
                .generation()
                .expect(GHOSTTY);
            if self.storage_seen != Some(storage) {
                self.storage_seen = Some(storage);
                let fingerprint = images::history_fingerprint(
                    &self.terminal,
                    &mut self.placement_iter,
                    now.pruned_rows,
                );
                if fingerprint != self.fingerprint {
                    self.fingerprint = fingerprint;
                    image_rev = image_rev.wrapping_add(1);
                }
            }
        }
        let history = History {
            generation,
            first: RowId(now.pruned_rows),
            top: RowId(now.pruned_rows + now.scrollback_rows),
            image_rev,
        };
        let moved = history != self.history;
        self.history = history;
        moved
    }

    /// Takes in what output changed, as frames.
    fn take_in(&mut self) {
        let (changed, imaged, other) = self.scan(false);
        if changed.is_empty() && !imaged && !other {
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
        if imaged {
            self.images_changed_at = self.frame_no;
        }
    }

    /// Up to `want` rows of history from `from`, read by scrolling the
    /// viewport there, within one page's bytes.
    fn read_rows(&mut self, from: RowId, want: usize) -> TermRows {
        let first = self.history.first;
        let mut styles = StyleTable::new();
        let mut rows: Vec<Row> = Vec::with_capacity(want);
        let mut drawn = Vec::new();
        let mut placed = std::collections::HashSet::new();
        let mut bytes = 0;
        while rows.len() < want && bytes < PAGE_ROW_BYTES {
            let at = from.0 + rows.len() as u64;
            let offset = usize::try_from(at - first.0).expect("history fits in memory");
            self.terminal
                .scroll_viewport(ScrollViewport::Row(offset))
                .expect(GHOSTTY);
            let snapshot = self.render.update(&self.terminal).expect(GHOSTTY);
            // The viewport's first row is page row `rows.len()`.
            images::read(
                &snapshot,
                &mut self.image_iter,
                &self.terminal,
                &mut self.keys,
                (
                    i32::try_from(rows.len()).expect("a page of at most MAX_PAGE_ROWS rows"),
                    &mut placed,
                ),
                &mut drawn,
            );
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
        self.terminal
            .scroll_viewport(ScrollViewport::Bottom)
            .expect(GHOSTTY);
        TermRows {
            generation: self.history.generation,
            from,
            styles: styles.entries(Self::style_ids(&rows)),
            images: images::finish(drawn, rows.len()),
            rows,
            image_rev: self.history.image_rev,
        }
    }

    /// Starts a frame in which every line counts as changed and older
    /// receivers need a snapshot.
    fn cut(&mut self) {
        self.frame_no += 1;
        self.changed_at.fill(self.frame_no);
        self.images_changed_at = self.frame_no;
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
        self.terminal
            .resize(cols, rows, CELL_PX.0, CELL_PX.1)
            .expect(GHOSTTY);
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
            cell_px: CellPx {
                width: u16::try_from(CELL_PX.0).expect("a cell of at most u16 pixels"),
                height: u16::try_from(CELL_PX.1).expect("a cell of at most u16 pixels"),
            },
            images: self.images.clone(),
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
            images: (self.images_changed_at > sent).then(|| self.images.clone()),
        }))
    }

    fn image(&mut self, key: ImageKey) -> Option<TermPixels> {
        self.keys.find(&self.terminal, key)
    }

    fn captured(&mut self) -> Vec<(ImageKey, TermPixels)> {
        self.keys.take_captured()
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
