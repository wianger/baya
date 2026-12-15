//! Ch2 terminal frames (design §5, route A). The host's `VtEngine` is the only
//! terminal state machine; clients rasterize these frames as they are.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::ids::{ImageKey, StyleId, TermId};

mod parts;

/// The most columns or rows a terminal may have.
pub const MAX_DIM: u16 = 1000;
/// The most bytes of one [`TermUp::Input`]: a paste.
pub const MAX_INPUT: usize = 1 << 20;
/// The most rows one [`TermRows`] page holds, whatever a client asks for.
pub const MAX_PAGE_ROWS: u16 = 512;
/// A [`TermRows`] page stops growing once its rows take about this much.
pub const PAGE_ROW_BYTES: usize = 256 << 10;
/// The longest link target a row carries; a longer one is not a link.
pub const MAX_URI: usize = 2048;
/// The most bytes of one cell's text in a frame: what a cell holds past it
/// (marks piled on marks) is cut at a character, so no row grows past what
/// a frame can carry.
pub const MAX_CELL_TEXT: usize = 32;
/// A snapshot larger than this goes in parts ([`TermFrame::Lines`]), and
/// a diff larger than this as a snapshot.
pub const FRAME_PART: usize = 1 << 20;
/// The most placements, other than placeholder cells, drawn in one window;
/// the topmost are kept.
pub const MAX_IMAGE_PLACEMENTS: usize = 256;
/// The most runs of placeholder cells drawn in one window.
pub const MAX_IMAGE_RUNS: usize = 1024;
/// The most images drawn in one window.
pub const MAX_IMAGE_DRAWS: usize = MAX_IMAGE_PLACEMENTS + MAX_IMAGE_RUNS;

/// What a client sends on Ch2.
///
/// Watching a terminal does not change its size: frames come at the size
/// it has, which the client scales. [`TermUp::Resize`] takes it over and
/// the program redraws at the client's size. Input and resizing need the
/// terminal attached. Sizes are 1 to [`MAX_DIM`] cells, input at most
/// [`MAX_INPUT`] bytes a frame.
///
/// Each attaching is a *watch*, numbered by the client, a new number each
/// time: everything sent for it carries the number, and the host takes
/// input and sizes only for a terminal's latest watch, so nothing meant
/// for one that was replaced reaches the terminal, and nothing sent for
/// it is taken for the new one's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum TermUp {
    /// The host's terminals now, as [`TermDown::Terms`], and again on
    /// every change.
    List,
    /// No more of the list, until [`TermUp::List`] again.
    Unlist,
    /// Starts a terminal; `argv` empty runs the host's shell. Answered with
    /// [`TermDown::Ran`] carrying the same `id`.
    Run {
        id: u32,
        cwd: String,
        argv: Vec<String>,
        cols: u16,
        rows: u16,
    },
    /// Frames of the terminal from a [`TermSnapshot`] on, as watch
    /// `watch`, replacing the terminal's earlier watch.
    Attach {
        term: TermId,
        watch: u64,
    },
    Detach {
        term: TermId,
        watch: u64,
    },
    /// Bytes for the program, already encoded for the terminal's modes.
    Input {
        term: TermId,
        watch: u64,
        bytes: Vec<u8>,
    },
    Resize {
        term: TermId,
        watch: u64,
        cols: u16,
        rows: u16,
    },
    /// Ends the terminal's program. Answered with [`TermDown::Killed`]
    /// carrying the same `id`.
    Kill {
        id: u32,
        term: TermId,
    },
}

/// What a host sends on Ch2.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum TermDown {
    Terms(Vec<TermEntry>),
    /// The host's terminals cannot be reached now; [`TermDown::Terms`]
    /// follows once they can.
    Unavailable {
        why: String,
    },
    Ran {
        id: u32,
        result: Result<TermId, String>,
    },
    /// How the [`TermUp::Kill`] with this `id` went.
    Killed {
        id: u32,
        result: Result<(), String>,
    },
    /// A frame for watch `watch`.
    Frame {
        watch: u64,
        frame: TermFrame,
    },
    /// No more frames for watch `watch`: the terminal ended (after its last
    /// frame), it cannot be attached, or the watch is not the terminal's
    /// latest.
    Detached {
        term: TermId,
        watch: u64,
        why: String,
    },
    /// Input or a size for watch `watch` was not taken, and will not be:
    /// the terminal is not reading what came before.
    Unsent {
        term: TermId,
        watch: u64,
    },
}

/// A terminal's size in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
}

impl TermSize {
    /// What a terminal starts at when no one said: resized when first
    /// watched by someone who knows better.
    pub const DEFAULT: Self = Self { cols: 80, rows: 24 };

    /// Itself if every side is at least 1 and at most [`MAX_DIM`], else
    /// [`TermSize::DEFAULT`]: a size hint never fails what it came with.
    #[must_use]
    pub fn usable(self) -> Self {
        let fits = |n: u16| (1..=MAX_DIM).contains(&n);
        if fits(self.cols) && fits(self.rows) {
            self
        } else {
            Self::DEFAULT
        }
    }
}

/// What a terminal is to a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum TermRole {
    /// The shell made for the session, in its folder, for its user.
    Companion,
    /// One its agent runs.
    Agent,
}

/// The session a terminal belongs to, and how.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TermAssociation {
    pub session: crate::ids::SessionId,
    pub role: TermRole,
    /// A companion's tag of its start: what asking to stop it names, as
    /// terminals may be numbered afresh.
    pub shell: Option<String>,
}

/// A terminal of the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TermEntry {
    pub id: TermId,
    pub name: Option<String>,
    pub argv: Vec<String>,
    pub cwd: String,
    /// Set by the program (OSC 0/2).
    pub title: String,
    pub cols: u16,
    pub rows: u16,
    /// The program's own word for what it is doing, if it reports one.
    pub status: Option<String>,
    /// How it ended; `None` while it runs.
    pub ended: Option<String>,
    /// The session it belongs to; `None` for the user's own.
    pub association: Option<TermAssociation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum TermFrame {
    Snapshot(TermSnapshot),
    Diff(TermDiff),
    /// The first rows of a snapshot too large for one frame: parts in
    /// order from the screen's top row, then the snapshot with the rest.
    Lines(TermLines),
}

/// Rows of snapshot `frame_no` that come before it, with the styles they
/// use that no earlier part of it carried. Held until the snapshot comes;
/// dropped if another comes instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TermLines {
    pub term_id: TermId,
    pub frame_no: u64,
    pub styles: Vec<StyleEntry>,
    pub lines: Vec<Row>,
}

/// The complete screen. Always safe to apply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TermSnapshot {
    pub term_id: TermId,
    pub frame_no: u64,
    pub cols: u16,
    pub rows: u16,
    pub cursor: Cursor,
    pub modes: TermModes,
    pub history: History,
    /// The style table referenced by `lines`, but for the styles its parts
    /// carried.
    pub styles: Vec<StyleEntry>,
    /// Exactly `rows` lines, counting those its parts carried first.
    pub lines: Vec<Row>,
    pub cell_px: CellPx,
    /// The screen's images, at most [`MAX_IMAGE_DRAWS`].
    pub images: Vec<ImageDraw>,
}

/// Changes from frame `base_frame`; dropped unless the receiver is exactly at
/// `base_frame`. Dimensions never change in a diff: a resize is a snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TermDiff {
    pub term_id: TermId,
    pub base_frame: u64,
    pub frame_no: u64,
    pub cursor: Cursor,
    pub modes: TermModes,
    pub history: History,
    /// Every style the changed rows use, whatever the receiver saw before.
    pub styles: Vec<StyleEntry>,
    pub changed: Vec<ChangedRow>,
    /// The screen's images when they changed (`Some([])` when the last
    /// one went), else `None`.
    pub images: Option<Vec<ImageDraw>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ChangedRow {
    pub index: u16,
    pub row: Row,
}

/// The rows above the screen, of the primary screen whichever is shown.
///
/// Rows are numbered from the first the terminal ever had: history is
/// rows `first..top`, and the screen's row `i` is row `top + i`. Numbers
/// name the same row only within one `generation`: a resize, a reset, an
/// erase of history or another engine starts a new one, and rows fetched
/// before it no longer apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct History {
    pub generation: u64,
    /// The oldest row kept.
    pub first: RowId,
    /// The screen's top row.
    pub top: RowId,
    /// Changes when the images drawn in history may have: one deleted or
    /// sent again, or one placed there. The images of a page read at
    /// another value are out of date; its rows are not.
    pub image_rev: u64,
}

/// A row's number, from the first row the terminal ever had.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Schema,
)]
pub struct RowId(pub u64);

/// A page of history rows, from a Bulk request: `rows[i]` is row
/// `from + i`. Its styles are its own: `rows` use only the IDs in
/// `styles`, which mean nothing outside the page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TermRows {
    pub generation: u64,
    pub from: RowId,
    pub rows: Vec<Row>,
    pub styles: Vec<StyleEntry>,
    /// The images drawn over these rows, the page's first row being row 0,
    /// at most [`MAX_IMAGE_DRAWS`].
    pub images: Vec<ImageDraw>,
    /// The `History::image_rev` the images were read at.
    pub image_rev: u64,
}

/// Why history rows were not served; the bounds are the history now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum RowsRefused {
    /// The rows were numbered in another generation.
    Stale(History),
    /// They are no longer kept, or not history (yet).
    Outside(History),
    /// The alternate screen is shown, or the terminal is not attached.
    Unavailable(String),
}

/// A line as runs of identical cells.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Row {
    pub runs: Vec<Run>,
    /// The line continues on the next row (soft wrap).
    pub wrapped: bool,
    /// Its hyperlinks (OSC 8), in column order, apart.
    pub links: Vec<Link>,
}

/// Columns `from..to` of a row link to `uri`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Link {
    pub from: u16,
    pub to: u16,
    pub uri: String,
}

impl Row {
    /// Number of terminal columns the row covers.
    #[must_use]
    pub fn columns(&self) -> usize {
        self.runs
            .iter()
            .map(|r| usize::from(r.count) * r.cell.width.columns())
            .sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Run {
    pub cell: Cell,
    pub count: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Cell {
    /// One grapheme cluster; empty for a blank cell.
    pub grapheme: String,
    pub width: CellWidth,
    pub style: StyleId,
}

/// Decided by the host; a wide cell covers its own column and the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum CellWidth {
    Narrow,
    Wide,
    /// The last column of a row whose wide character went on to the next
    /// row: blank, and not text (copying leaves it out).
    WrapPad,
}

impl CellWidth {
    #[must_use]
    pub const fn columns(self) -> usize {
        match self {
            Self::Narrow | Self::WrapPad => 1,
            Self::Wide => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct StyleEntry {
    pub id: StyleId,
    pub style: Style,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub underline_color: Color,
    pub underline: Underline,
    /// [`Style`] attribute bits (`BOLD` …).
    pub attrs: u16,
}

impl Style {
    pub const BOLD: u16 = 1 << 0;
    pub const FAINT: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    pub const BLINK: u16 = 1 << 3;
    pub const INVERSE: u16 = 1 << 4;
    pub const INVISIBLE: u16 = 1 << 5;
    pub const STRIKETHROUGH: u16 = 1 << 6;
    pub const OVERLINE: u16 = 1 << 7;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Color {
    Default,
    Indexed(u8),
    Rgb([u8; 3]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Underline {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Cursor {
    pub col: u16,
    pub row: u16,
    pub visible: bool,
    pub blinking: bool,
    pub shape: CursorShape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum CursorShape {
    Block,
    BlockHollow,
    Bar,
    Underline,
}

/// Input-affecting terminal modes the client must honour when encoding keys
/// and mouse events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TermModes {
    /// [`TermModes`] bits (`APP_CURSOR_KEYS` …).
    pub bits: u32,
    /// Kitty keyboard protocol flags currently pushed.
    pub kitty_keyboard: u8,
}

impl TermModes {
    pub const APP_CURSOR_KEYS: u32 = 1 << 0;
    pub const APP_KEYPAD: u32 = 1 << 1;
    pub const BRACKETED_PASTE: u32 = 1 << 2;
    pub const FOCUS_EVENTS: u32 = 1 << 3;
    pub const ALT_SCREEN: u32 = 1 << 4;
    pub const MOUSE_X10: u32 = 1 << 5;
    pub const MOUSE_NORMAL: u32 = 1 << 6;
    pub const MOUSE_BUTTON: u32 = 1 << 7;
    pub const MOUSE_ANY: u32 = 1 << 8;
    pub const MOUSE_SGR: u32 = 1 << 9;
    /// On the alternate screen, scrolling is sent as cursor keys (1007).
    pub const ALT_SCROLL: u32 = 1 << 10;
    /// Mouse reports in UTF-8 (1005).
    pub const MOUSE_UTF8: u32 = 1 << 11;
    /// Mouse reports as urxvt's decimal (1015).
    pub const MOUSE_URXVT: u32 = 1 << 12;
}

/// The size of a cell in the host's pixels, which image geometry is in.
/// Programs are told the same size, so they size their images for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct CellPx {
    pub width: u16,
    pub height: u16,
}

/// Where an image is drawn relative to the text. A window is drawn from
/// the bottom up: `BelowBackground` images, cell backgrounds, `BelowText`
/// images, text, `AboveText` images; within a layer, in list order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ImageLayer {
    BelowBackground,
    BelowText,
    AboveText,
}

/// A rectangle in an image's own pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ImageRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Cells of a window: rows from the window's first, negative above it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct CellRect {
    pub col: u16,
    pub row: i32,
    pub cols: u16,
    pub rows: u16,
}

/// An image drawn in a window of a terminal: the screen, or a page of
/// history. Positions are in the host's pixels ([`CellPx`]) from the top
/// left of the window's first row, and may be negative.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ImageDraw {
    /// The image's pixels, fetched over Bulk.
    pub key: ImageKey,
    /// The image's size in its own pixels.
    pub image_width: u32,
    pub image_height: u32,
    /// The part of the image drawn.
    pub source: ImageRect,
    /// Where `source` is drawn, scaled to fill it. The pieces of one
    /// placement drawn over placeholder cells share this rectangle and
    /// differ in `clip`, so they meet exactly.
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// The only cells it is drawn in (and only within the window).
    pub clip: CellRect,
    pub layer: ImageLayer,
}

impl ImageDraw {
    /// Whether it is drawable: sizes not zero, `source` within the image.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let s = self.source;
        self.width > 0
            && self.height > 0
            && self.clip.cols > 0
            && self.clip.rows > 0
            && s.width > 0
            && s.height > 0
            && s.x
                .checked_add(s.width)
                .is_some_and(|r| r <= self.image_width)
            && s.y
                .checked_add(s.height)
                .is_some_and(|b| b <= self.image_height)
    }
}
