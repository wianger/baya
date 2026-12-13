//! A screen as quads (design §9): per row, its backgrounds, glyphs and
//! lines, rebuilt only when the row or the styles it uses change; above
//! them the cursor and the text the keyboard is still composing.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "grid pixels: pixel sizes and positions stay far below 2^23"
)]

use std::collections::BTreeMap;

use core_schema::ids::StyleId;
use core_schema::term::{CellWidth, Cursor, CursorShape, Row, Style, Underline};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::atlas::{Atlas, Key, Placed, Slot};
use crate::color::{Rgba, Theme};
use crate::font::{Fonts, Slant};
use crate::raster::{Kind, Line, Raster};

/// One rectangle to draw, as the GPU reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Quad {
    /// x, y, width, height on the grid, in pixels.
    pub(crate) rect: [f32; 4],
    /// x, y, width, height on its atlas page, in pixels.
    pub(crate) uv: [f32; 4],
    /// RGBA, straight alpha.
    pub(crate) color: u32,
    /// [`SOLID`], [`MASK`] or [`COLOR`], the page in the bits above 8.
    pub(crate) what: u32,
}

pub(crate) const SOLID: u32 = 0;
pub(crate) const MASK: u32 = 1;
pub(crate) const COLOR: u32 = 2;

impl Quad {
    fn solid(x: u32, y: u32, w: u32, h: u32, color: Rgba) -> Self {
        Self {
            rect: [x as f32, y as f32, w as f32, h as f32],
            uv: [0.0; 4],
            color: color.packed(),
            what: SOLID,
        }
    }

    fn glyph(x: u32, y: u32, placed: Placed, color: Rgba) -> Self {
        let kind = match placed.slot.kind {
            Kind::Mask => MASK,
            Kind::Color => COLOR,
        };
        Self {
            rect: [x as f32, y as f32, placed.w as f32, placed.h as f32],
            uv: [
                placed.x as f32,
                placed.y as f32,
                placed.w as f32,
                placed.h as f32,
            ],
            color: color.packed(),
            what: kind | placed.slot.page << 8,
        }
    }

    /// The grid rows it touches.
    pub(crate) fn rows(&self, cell_h: u32) -> std::ops::Range<usize> {
        let top = self.rect[1].max(0.0) as u32 / cell_h.max(1);
        let bottom = ((self.rect[1] + self.rect[3]).max(0.0) as u32).div_ceil(cell_h.max(1));
        top as usize..bottom as usize
    }
}

/// How many background quads a row of `cols` cells can need: one a cell.
pub(crate) const fn background_capacity(cols: u16) -> usize {
    cols as usize
}

/// How many quads over the backgrounds a row of `cols` cells can need: a
/// glyph and four lines a cell.
pub(crate) const fn foreground_capacity(cols: u16) -> usize {
    cols as usize * 5
}

/// How many quads the cursor and composing text can need.
pub(crate) const fn overlay_capacity(cols: u16) -> usize {
    cols as usize * 2 + 8
}

/// What the screen does not say: focus, the blink, the composing text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Overlay {
    pub focused: bool,
    /// The blinking cursor's phase: shown or hidden.
    pub blink_on: bool,
    pub preedit: String,
}

#[derive(Default)]
struct RowCache {
    /// What the quads were built from.
    source: Option<(Row, Vec<Style>)>,
    /// Backgrounds, then what is drawn over them (images go between).
    quads: Vec<Quad>,
    backgrounds: usize,
    slots: Vec<Slot>,
}

/// Quads for every row of the screen and for what lies on top.
#[derive(Default)]
pub(crate) struct Layout {
    cols: u16,
    rows: Vec<RowCache>,
    overlay: Vec<Quad>,
}

impl std::fmt::Debug for Layout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Layout")
            .field("cols", &self.cols)
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

/// What a build draws: rows, each with the style of each of its runs, and
/// the cursor.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Grid {
    pub(crate) cols: u16,
    pub(crate) rows: Vec<(Row, Vec<Style>)>,
    /// Its row counted in `rows`; `None` while it is not among them.
    pub(crate) cursor: Option<Cursor>,
    /// The columns of each row that are selected.
    pub(crate) selected: Vec<(usize, std::ops::Range<u16>)>,
}

#[cfg(test)]
impl Grid {
    /// The screen as it is.
    pub(crate) fn live(screen: &core_reducer::Screen) -> Self {
        Self {
            cols: screen.cols,
            rows: screen
                .lines
                .iter()
                .map(|row| styled(row, &screen.styles))
                .collect(),
            cursor: Some(screen.cursor),
            selected: Vec::new(),
        }
    }
}

/// `row` with the style of each of its runs, from `styles`.
pub(crate) fn styled(row: &Row, styles: &BTreeMap<StyleId, Style>) -> (Row, Vec<Style>) {
    let resolved = row
        .runs
        .iter()
        .map(|r| styles.get(&r.cell.style).copied().unwrap_or(DEFAULT_STYLE))
        .collect();
    (row.clone(), resolved)
}

/// A row of `cols` blank cells.
pub(crate) fn blank(cols: u16) -> (Row, Vec<Style>) {
    let row = Row {
        runs: vec![core_schema::term::Run {
            cell: core_schema::term::Cell {
                grapheme: String::new(),
                width: CellWidth::Narrow,
                style: StyleId(0),
            },
            count: cols,
        }],
        wrapped: false,
        links: Vec::new(),
    };
    (row, vec![DEFAULT_STYLE])
}

/// Which parts changed in a build.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Changed {
    /// Every row's quads are new (another size, theme or font).
    pub(crate) all: bool,
    pub(crate) rows: Vec<usize>,
    /// The rows the overlay covered before and covers now.
    pub(crate) overlay_rows: Vec<usize>,
}

/// What a build draws with.
pub(crate) struct Tools<'a> {
    pub(crate) fonts: &'a mut Fonts,
    pub(crate) raster: &'a mut Raster,
    pub(crate) atlas: &'a mut Atlas,
    pub(crate) theme: &'a Theme,
}

impl Layout {
    pub(crate) fn cols(&self) -> u16 {
        self.cols
    }

    #[cfg(test)]
    pub(crate) fn row(&self, row: usize) -> &[Quad] {
        &self.rows[row].quads
    }

    /// A row's backgrounds, and what is drawn over them.
    pub(crate) fn parts(&self, row: usize) -> (&[Quad], &[Quad]) {
        let cache = &self.rows[row];
        cache.quads.split_at(cache.backgrounds)
    }

    pub(crate) fn rows(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn overlay(&self) -> &[Quad] {
        &self.overlay
    }

    /// Forget every row: the next build draws them all.
    pub(crate) fn invalidate(&mut self) {
        self.rows.clear();
    }

    pub(crate) fn build(
        &mut self,
        grid: Grid,
        overlay: &Overlay,
        tools: &mut Tools<'_>,
    ) -> Changed {
        let mut changed = Changed::default();
        if self.cols != grid.cols || self.rows.len() != grid.rows.len() {
            self.cols = grid.cols;
            self.rows = grid.rows.iter().map(|_| RowCache::default()).collect();
            changed.all = true;
        }
        let overlay_quads = build_overlay(&grid, overlay, tools);
        let sources = grid.rows;
        tools.atlas.begin_frame();
        // What stays on screen keeps its slots before anything new is drawn.
        for (cache, source) in self.rows.iter().zip(&sources) {
            if cache.source.as_ref() == Some(source) {
                for slot in &cache.slots {
                    tools.atlas.touch(*slot);
                }
            }
        }
        for (i, source) in sources.into_iter().enumerate() {
            let cache = &mut self.rows[i];
            if cache.source.as_ref() == Some(&source) {
                continue;
            }
            let (quads, backgrounds, slots) = build_row(i, &source, tools);
            *cache = RowCache {
                source: Some(source),
                quads,
                backgrounds,
                slots,
            };
            changed.rows.push(i);
        }
        let ch = tools.fonts.metrics.cell_h;
        let before: Vec<usize> = self.overlay.iter().flat_map(|q| q.rows(ch)).collect();
        if overlay_quads != self.overlay {
            changed.overlay_rows = before;
            changed
                .overlay_rows
                .extend(overlay_quads.iter().flat_map(|q| q.rows(ch)));
            changed.overlay_rows.sort_unstable();
            changed.overlay_rows.dedup();
            changed.overlay_rows.retain(|r| *r < self.rows.len());
        }
        self.overlay = overlay_quads;
        changed
    }
}

/// How strongly selected cells are tinted.
const SELECTED_ALPHA: u8 = 0x5c;

const DEFAULT_STYLE: Style = Style {
    fg: core_schema::term::Color::Default,
    bg: core_schema::term::Color::Default,
    underline_color: core_schema::term::Color::Default,
    underline: Underline::None,
    attrs: 0,
};

fn slant(style: &Style) -> Slant {
    Slant {
        bold: style.attrs & Style::BOLD != 0,
        italic: style.attrs & Style::ITALIC != 0,
    }
}

/// The glyph for `text` in `cols` cells, from the atlas.
fn glyph(text: &str, slant: Slant, cols: u32, tools: &mut Tools<'_>) -> Option<Placed> {
    let key = Key::Text {
        text: text.into(),
        slant,
        cols: u8::try_from(cols).unwrap_or(2),
    };
    let Tools {
        fonts,
        raster,
        atlas,
        ..
    } = tools;
    atlas.get(&key, || raster.text(fonts, text, slant, cols))
}

/// Appends a solid line, joining it to the last one when they continue
/// each other.
#[expect(clippy::float_cmp, reason = "quads sit on whole pixels")]
fn push_line(quads: &mut Vec<Quad>, q: Quad) {
    if let Some(last) = quads.last_mut()
        && last.what == SOLID
        && last.color == q.color
        && last.rect[1] == q.rect[1]
        && last.rect[3] == q.rect[3]
        && last.rect[0] + last.rect[2] == q.rect[0]
    {
        last.rect[2] += q.rect[2];
        return;
    }
    quads.push(q);
}

fn build_row(
    row: usize,
    (cells, styles): &(Row, Vec<Style>),
    tools: &mut Tools<'_>,
) -> (Vec<Quad>, usize, Vec<Slot>) {
    let m = tools.fonts.metrics;
    let theme = *tools.theme;
    let y = u32::try_from(row).unwrap_or(u32::MAX) * m.cell_h;
    let mut backgrounds = Vec::new();
    let mut glyphs = Vec::new();
    let mut lines = Vec::new();
    let mut slots = Vec::new();
    let mut col = 0u32;
    for (run, style) in cells.runs.iter().zip(styles) {
        let cols = match run.cell.width {
            CellWidth::Narrow | CellWidth::WrapPad => 1,
            CellWidth::Wide => 2,
        };
        let (fg, bg) = theme.cell(style);
        let slant = slant(style);
        let shown = style.attrs & Style::INVISIBLE == 0;
        for _ in 0..run.count {
            let (x, w) = (col * m.cell_w, cols * m.cell_w);
            if bg != theme.bg {
                push_line(
                    &mut backgrounds,
                    Quad::solid(x, y, w, m.cell_h, Rgba::opaque(bg)),
                );
            }
            if shown
                && !run.cell.grapheme.is_empty()
                && let Some(placed) = glyph(&run.cell.grapheme, slant, cols, tools)
            {
                let tint = if placed.slot.kind == Kind::Color {
                    Rgba([255, 255, 255, fg.0[3]])
                } else {
                    fg
                };
                glyphs.push(Quad::glyph(x, y, placed, tint));
                slots.push(placed.slot);
            }
            if shown {
                decorate(&mut lines, &mut slots, style, (x, y, cols), fg, tools);
            }
            col += cols;
        }
    }
    let count = backgrounds.len();
    backgrounds.append(&mut glyphs);
    backgrounds.append(&mut lines);
    (backgrounds, count, slots)
}

/// A cell's underline, strikethrough and overline.
fn decorate(
    quads: &mut Vec<Quad>,
    slots: &mut Vec<Slot>,
    style: &Style,
    (x, y, cols): (u32, u32, u32),
    fg: Rgba,
    tools: &mut Tools<'_>,
) {
    let m = tools.fonts.metrics;
    let w = cols * m.cell_w;
    let color = tools.theme.underline(style, fg);
    let sprite = |line: Line, tools: &mut Tools<'_>| {
        let key = Key::Line {
            line,
            cols: u8::try_from(cols).unwrap_or(2),
        };
        let Tools {
            fonts,
            raster,
            atlas,
            ..
        } = tools;
        atlas.get(&key, || raster.line(&fonts.metrics, line, cols))
    };
    match style.underline {
        Underline::None => {}
        Underline::Single => push_line(
            quads,
            Quad::solid(x, y + m.underline_y, w, m.underline_h, color),
        ),
        Underline::Double => {
            push_line(
                quads,
                Quad::solid(x, y + m.underline_y, w, m.underline_h, color),
            );
            let second = (m.underline_y + m.underline_h * 2).min(m.cell_h - m.underline_h);
            push_line(quads, Quad::solid(x, y + second, w, m.underline_h, color));
        }
        Underline::Curly | Underline::Dotted | Underline::Dashed => {
            let line = match style.underline {
                Underline::Curly => Line::Curly,
                Underline::Dotted => Line::Dotted,
                _ => Line::Dashed,
            };
            if let Some(placed) = sprite(line, tools) {
                quads.push(Quad::glyph(x, y, placed, color));
                slots.push(placed.slot);
            }
        }
    }
    if style.attrs & Style::STRIKETHROUGH != 0 {
        push_line(quads, Quad::solid(x, y + m.strike_y, w, m.strike_h, fg));
    }
    if style.attrs & Style::OVERLINE != 0 {
        push_line(quads, Quad::solid(x, y, w, m.underline_h, color));
    }
}

/// The cell at `col` of `row`: where it starts, how wide, what it holds,
/// and its run.
fn cell_at(row: &Row, col: u16) -> Option<(u16, u32, &core_schema::term::Cell, usize)> {
    let mut at = 0u16;
    for (i, run) in row.runs.iter().enumerate() {
        let w = run.cell.width.columns() as u16;
        let span = run.count * w;
        if col < at + span {
            let start = at + (col - at) / w * w;
            return Some((start, u32::from(w), &run.cell, i));
        }
        at += span;
    }
    None
}

#[expect(clippy::many_single_char_names, reason = "geometry: x, y, w, h, t")]
fn build_overlay(grid: &Grid, overlay: &Overlay, tools: &mut Tools<'_>) -> Vec<Quad> {
    let m = tools.fonts.metrics;
    let theme = *tools.theme;
    let mut quads = Vec::new();
    // Selected cells: the cursor's colour, faint, over the text.
    let mark = Rgba([
        theme.cursor.0[0],
        theme.cursor.0[1],
        theme.cursor.0[2],
        SELECTED_ALPHA,
    ]);
    for (row, cols) in &grid.selected {
        let y = u32::try_from(*row).unwrap_or(u32::MAX) * m.cell_h;
        let x = u32::from(cols.start) * m.cell_w;
        let w = u32::from(cols.end - cols.start) * m.cell_w;
        quads.push(Quad::solid(x, y, w, m.cell_h, mark));
    }
    let Some(cursor) = grid.cursor else {
        return quads;
    };
    let Some((row, styles)) = grid.rows.get(usize::from(cursor.row)) else {
        return quads;
    };
    let y = u32::from(cursor.row) * m.cell_h;
    if !overlay.preedit.is_empty() {
        preedit(&mut quads, grid.cols, cursor, &overlay.preedit, y, tools);
        return quads;
    }
    if !cursor.visible || (cursor.blinking && overlay.focused && !overlay.blink_on) {
        return quads;
    }
    let (start, cols, cell) =
        cell_at(row, cursor.col).map_or((cursor.col, 1, None), |(s, w, c, i)| {
            let style = styles.get(i).copied().unwrap_or(DEFAULT_STYLE);
            (s, w, Some((c, style)))
        });
    let (x, w) = (u32::from(start) * m.cell_w, cols * m.cell_w);
    let color = Rgba::opaque(theme.cursor);
    let shape = if overlay.focused {
        cursor.shape
    } else {
        CursorShape::BlockHollow
    };
    let t = m.underline_h.max(1);
    match shape {
        CursorShape::Block => {
            quads.push(Quad::solid(x, y, w, m.cell_h, color));
            if let Some((cell, style)) = cell.filter(|(c, _)| !c.grapheme.is_empty())
                && let Some(placed) = glyph(&cell.grapheme, slant(&style), cols, tools)
            {
                let tint = if placed.slot.kind == Kind::Color {
                    Rgba([255; 4])
                } else {
                    Rgba::opaque(theme.cursor_text)
                };
                quads.push(Quad::glyph(x, y, placed, tint));
            }
        }
        CursorShape::BlockHollow => {
            quads.push(Quad::solid(x, y, w, t, color));
            quads.push(Quad::solid(x, y + m.cell_h - t, w, t, color));
            quads.push(Quad::solid(x, y + t, t, m.cell_h - 2 * t, color));
            quads.push(Quad::solid(x + w - t, y + t, t, m.cell_h - 2 * t, color));
        }
        CursorShape::Bar => quads.push(Quad::solid(x, y, (m.cell_w / 8).max(2), m.cell_h, color)),
        CursorShape::Underline => {
            let h = (t * 2).min(m.cell_h);
            quads.push(Quad::solid(x, y + m.cell_h - h, w, h, color));
        }
    }
    quads
}

/// Text being composed, at the cursor, underlined, with a bar after it;
/// pulled left when it would run off the row.
fn preedit(
    quads: &mut Vec<Quad>,
    cols: u16,
    cursor: Cursor,
    text: &str,
    y: u32,
    tools: &mut Tools<'_>,
) {
    let m = tools.fonts.metrics;
    let theme = *tools.theme;
    let graphemes: Vec<(&str, u32)> = text
        .graphemes(true)
        .map(|g| (g, u32::try_from(g.width().clamp(1, 2)).unwrap_or(1)))
        .collect();
    let total: u32 = graphemes.iter().map(|(_, w)| w).sum();
    let cols = u32::from(cols);
    let start = u32::from(cursor.col).min(cols.saturating_sub(total));
    let x0 = start * m.cell_w;
    let width = total.min(cols) * m.cell_w;
    let fg = Rgba::opaque(theme.fg);
    quads.push(Quad::solid(
        x0,
        y,
        width,
        m.cell_h,
        Rgba::opaque(theme.preedit_bg),
    ));
    let mut col = start;
    for (g, w) in graphemes {
        if col + w > cols {
            break;
        }
        if let Some(placed) = glyph(g, Slant::default(), w, tools) {
            let tint = if placed.slot.kind == Kind::Color {
                Rgba([255; 4])
            } else {
                fg
            };
            quads.push(Quad::glyph(col * m.cell_w, y, placed, tint));
        }
        col += w;
    }
    quads.push(Quad::solid(x0, y + m.underline_y, width, m.underline_h, fg));
    let bar_x = (col * m.cell_w).min(cols * m.cell_w - (m.cell_w / 8).max(2));
    quads.push(Quad::solid(
        bar_x,
        y,
        (m.cell_w / 8).max(2),
        m.cell_h,
        Rgba::opaque(theme.cursor),
    ));
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use core_reducer::Screen;
    use core_schema::ids::{StyleId, TermId};
    use core_schema::term::{Cell, Color, Cursor, Run, TermModes};

    use super::*;
    use crate::color::tests::theme;
    use crate::font::tests::{Nothing, bundled};

    pub(crate) fn cell(text: &str, width: CellWidth, style: u16) -> Run {
        Run {
            cell: Cell {
                grapheme: text.to_owned(),
                width,
                style: StyleId(style),
            },
            count: 1,
        }
    }

    pub(crate) fn line(text: &str, cols: u16) -> Row {
        let mut runs: Vec<Run> = text
            .chars()
            .map(|c| cell(&c.to_string(), CellWidth::Narrow, 0))
            .collect();
        let used = u16::try_from(runs.len()).unwrap();
        if used < cols {
            let mut blank = cell("", CellWidth::Narrow, 0);
            blank.count = cols - used;
            runs.push(blank);
        }
        Row {
            runs,
            wrapped: false,
            links: Vec::new(),
        }
    }

    pub(crate) fn screen(lines: Vec<Row>, cols: u16, styles: Vec<(u16, Style)>) -> Screen {
        let mut table = BTreeMap::from([(StyleId(0), DEFAULT_STYLE)]);
        table.extend(styles.into_iter().map(|(id, s)| (StyleId(id), s)));
        Screen {
            term_id: TermId(1),
            frame_no: 1,
            cols,
            rows: u16::try_from(lines.len()).unwrap(),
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
            history: core_schema::term::History {
                generation: 0,
                first: core_schema::term::RowId(0),
                top: core_schema::term::RowId(0),
                image_rev: 0,
            },
            styles: table,
            lines,
            cell_px: core_schema::term::CellPx {
                width: 10,
                height: 20,
            },
            images: Vec::new(),
        }
    }

    pub(crate) struct Kit {
        pub(crate) fonts: Fonts,
        pub(crate) raster: Raster,
        pub(crate) atlas: Atlas,
        pub(crate) theme: Theme,
    }

    impl Kit {
        pub(crate) fn new() -> Self {
            let fonts = Fonts::new(&bundled(), Box::new(Nothing), 16).unwrap();
            let cell = (fonts.metrics.cell_w, fonts.metrics.cell_h);
            Self {
                fonts,
                raster: Raster::new(),
                atlas: Atlas::new(512, 4, 2, cell),
                theme: theme(),
            }
        }

        pub(crate) fn tools(&mut self) -> Tools<'_> {
            Tools {
                fonts: &mut self.fonts,
                raster: &mut self.raster,
                atlas: &mut self.atlas,
                theme: &self.theme,
            }
        }
    }

    fn red_bg() -> Style {
        Style {
            bg: Color::Indexed(1),
            ..DEFAULT_STYLE
        }
    }

    #[test]
    fn only_rows_that_changed_are_built_again() {
        let mut kit = Kit::new();
        let mut layout = Layout::default();
        let overlay = Overlay {
            focused: true,
            blink_on: true,
            preedit: String::new(),
        };
        let mut s = screen(vec![line("ab", 4), line("cd", 4)], 4, vec![(1, red_bg())]);
        let first = layout.build(Grid::live(&s), &overlay, &mut kit.tools());
        assert!(first.all);
        assert_eq!(first.rows, [0, 1]);
        // Two glyphs, no background (default).
        assert_eq!(layout.row(0).len(), 2);
        let again = layout.build(Grid::live(&s), &overlay, &mut kit.tools());
        assert_eq!(again, Changed::default());
        // A style the second row uses changes: only it is built again.
        s.lines[1].runs[0].cell.style = StyleId(1);
        let changed = layout.build(Grid::live(&s), &overlay, &mut kit.tools());
        assert_eq!(changed.rows, [1]);
        // The new background comes first, under the glyphs.
        assert_eq!(layout.row(1)[0].what, SOLID);
        s.styles.insert(
            StyleId(1),
            Style {
                bg: Color::Indexed(2),
                ..DEFAULT_STYLE
            },
        );
        assert_eq!(
            layout
                .build(Grid::live(&s), &overlay, &mut kit.tools())
                .rows,
            [1]
        );
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "quads sit on whole pixels")]
    fn backgrounds_and_underlines_join_across_cells() {
        let mut kit = Kit::new();
        let mut layout = Layout::default();
        let underlined = Style {
            underline: Underline::Single,
            ..red_bg()
        };
        let mut row = line("", 6);
        row.runs = vec![
            Run {
                count: 4,
                ..cell("x", CellWidth::Narrow, 1)
            },
            Run {
                count: 2,
                ..cell("", CellWidth::Narrow, 0)
            },
        ];
        let s = screen(vec![row], 6, vec![(1, underlined)]);
        layout.build(Grid::live(&s), &Overlay::default(), &mut kit.tools());
        let quads = layout.row(0);
        let cw = kit.fonts.metrics.cell_w as f32;
        let solids: Vec<&Quad> = quads.iter().filter(|q| q.what == SOLID).collect();
        // One background and one underline, each four cells long.
        assert_eq!(solids.len(), 2, "{quads:?}");
        assert!(solids.iter().all(|q| q.rect[2] == 4.0 * cw));
        assert_eq!(quads.iter().filter(|q| q.what & 0xff == MASK).count(), 4);
    }

    #[test]
    fn the_cursor_covers_a_wide_cell_and_hides_in_its_blink() {
        let mut kit = Kit::new();
        let mut layout = Layout::default();
        let mut row = line("", 4);
        row.runs = vec![
            cell("中", CellWidth::Wide, 0),
            Run {
                count: 2,
                ..cell("", CellWidth::Narrow, 0)
            },
        ];
        let mut s = screen(vec![row], 4, vec![]);
        s.cursor.col = 1;
        let shown = Overlay {
            focused: true,
            blink_on: true,
            preedit: String::new(),
        };
        layout.build(Grid::live(&s), &shown, &mut kit.tools());
        let m = kit.fonts.metrics;
        let block = layout.overlay()[0];
        assert_eq!(
            block.rect,
            [0.0, 0.0, (2 * m.cell_w) as f32, m.cell_h as f32]
        );
        // Unfocused: a hollow box, four sides.
        let unfocused = Overlay {
            focused: false,
            ..shown.clone()
        };
        layout.build(Grid::live(&s), &unfocused, &mut kit.tools());
        assert_eq!(layout.overlay().len(), 4);
        // Blinking, in its hidden phase: nothing.
        s.cursor.blinking = true;
        let hidden = Overlay {
            blink_on: false,
            ..shown
        };
        let changed = layout.build(Grid::live(&s), &hidden, &mut kit.tools());
        assert_eq!(layout.overlay(), []);
        assert_eq!(changed.overlay_rows, [0]);
    }

    #[test]
    fn composing_text_sits_at_the_cursor_and_stays_on_the_row() {
        let mut kit = Kit::new();
        let mut layout = Layout::default();
        let mut s = screen(vec![line("", 6)], 6, vec![]);
        s.cursor.col = 4;
        let composing = Overlay {
            focused: true,
            blink_on: true,
            preedit: "nihao".to_owned(),
        };
        layout.build(Grid::live(&s), &composing, &mut kit.tools());
        let m = kit.fonts.metrics;
        let bg = layout.overlay()[0];
        // Five columns wide, pulled left from column 4 to column 1.
        assert_eq!(bg.rect[0], m.cell_w as f32);
        assert_eq!(bg.rect[2], (5 * m.cell_w) as f32);
    }
}
