//! Ch2 terminal frames (design §5, route A). The host's `VtEngine` is the only
//! terminal state machine; clients rasterize these frames as they are.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::ids::{BlobHash, StyleId, TermId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum TermFrame {
    Snapshot(TermSnapshot),
    Diff(TermDiff),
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
    /// The full style table referenced by `lines`.
    pub styles: Vec<StyleEntry>,
    /// Exactly `rows` lines.
    pub lines: Vec<Row>,
    pub images: Vec<ImagePlacement>,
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
    /// Every style the changed rows use, whatever the receiver saw before.
    pub styles: Vec<StyleEntry>,
    pub changed: Vec<ChangedRow>,
    /// `None` when placements are unchanged.
    pub images: Option<Vec<ImagePlacement>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ChangedRow {
    pub index: u16,
    pub row: Row,
}

/// A line as runs of identical cells.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Row {
    pub runs: Vec<Run>,
    /// The line continues on the next row (soft wrap).
    pub wrapped: bool,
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
}

impl CellWidth {
    #[must_use]
    pub const fn columns(self) -> usize {
        match self {
            Self::Narrow => 1,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ImagePlacement {
    pub blob: BlobHash,
    pub col: u16,
    /// May be negative when the image is partly scrolled off the top.
    pub row: i32,
    pub cols: u16,
    pub rows: u16,
    pub z: i32,
}
