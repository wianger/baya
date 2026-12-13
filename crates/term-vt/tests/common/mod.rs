//! Shared by the term-vt tests: a receiver that applies frames as a client
//! does, and cell-by-cell comparison with the engine's own screen.

#![allow(dead_code, reason = "each test binary uses part of this module")]

use std::fmt::Write as _;

use core_reducer::{Screen, TermOutcome, Terminal};
use core_schema::term::{CellWidth, Color, Style, TermFrame, Underline};

/// What a cell looks like, independent of style numbering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) grapheme: String,
    pub(crate) width: CellWidth,
    pub(crate) style: Style,
    pub(crate) count: u16,
}

/// A screen with style IDs resolved: two screens draw the same exactly
/// when these are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Drawn {
    pub(crate) frame_no: u64,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) cursor: core_schema::term::Cursor,
    pub(crate) modes: core_schema::term::TermModes,
    pub(crate) lines: Vec<(Vec<Look>, bool)>,
    pub(crate) images: Vec<core_schema::term::ImageDraw>,
}

#[must_use]
pub(crate) fn drawn(screen: &Screen) -> Drawn {
    Drawn {
        frame_no: screen.frame_no,
        cols: screen.cols,
        rows: screen.rows,
        cursor: screen.cursor,
        modes: screen.modes,
        images: screen.images.clone(),
        lines: screen
            .lines
            .iter()
            .map(|row| {
                let looks = row
                    .runs
                    .iter()
                    .map(|run| Look {
                        grapheme: run.cell.grapheme.clone(),
                        width: run.cell.width,
                        style: screen.styles[&run.cell.style],
                        count: run.count,
                    })
                    .collect();
                (looks, row.wrapped)
            })
            .collect(),
    }
}

/// Applies `frame`, which must be accepted.
pub(crate) fn apply(receiver: &mut Terminal, frame: TermFrame) {
    let (next, outcome) = std::mem::take(receiver).apply(frame);
    assert_eq!(outcome, TermOutcome::Applied);
    *receiver = next;
}

fn color(c: Color) -> String {
    match c {
        Color::Default => "-".to_owned(),
        Color::Indexed(i) => format!("{i}"),
        Color::Rgb([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
    }
}

fn describe(style: &Style) -> String {
    let mut out = format!("fg {} bg {}", color(style.fg), color(style.bg));
    if style.underline != Underline::None {
        let _ = write!(
            out,
            " underline {:?} {}",
            style.underline,
            color(style.underline_color)
        );
    }
    for (bit, name) in [
        (Style::BOLD, "bold"),
        (Style::FAINT, "faint"),
        (Style::ITALIC, "italic"),
        (Style::BLINK, "blink"),
        (Style::INVERSE, "inverse"),
        (Style::INVISIBLE, "invisible"),
        (Style::STRIKETHROUGH, "strike"),
        (Style::OVERLINE, "overline"),
    ] {
        if style.attrs & bit != 0 {
            out.push(' ');
            out.push_str(name);
        }
    }
    out
}

/// The screen for people: text between bars (`~` marks a soft wrap), then
/// every styled run, cursor and modes.
#[must_use]
pub(crate) fn render(screen: &Screen) -> String {
    let mut out = String::new();
    let mut styled = Vec::new();
    for (y, row) in screen.lines.iter().enumerate() {
        out.push('|');
        // Consecutive cells of one style are listed once.
        let mut span: Option<(usize, usize, Style)> = None;
        let mut x = 0;
        for run in &row.runs {
            let style = screen.styles[&run.cell.style];
            let columns = usize::from(run.count) * run.cell.width.columns();
            span = match span {
                Some((start, len, s)) if s == style => Some((start, len + columns, s)),
                Some((start, len, s)) => {
                    if s != Style::default_look() {
                        styled.push(format!("  {y}:{start}+{len} {}", describe(&s)));
                    }
                    Some((x, columns, style))
                }
                None => Some((x, columns, style)),
            };
            for _ in 0..run.count {
                if run.cell.grapheme.is_empty() {
                    out.push(' ');
                } else {
                    out.push_str(&run.cell.grapheme);
                }
            }
            x += columns;
        }
        if let Some((start, len, s)) = span
            && s != Style::default_look()
        {
            styled.push(format!("  {y}:{start}+{len} {}", describe(&s)));
        }
        out.push_str(if row.wrapped { "~\n" } else { "|\n" });
    }
    for line in styled {
        out.push_str(&line);
        out.push('\n');
    }
    let c = screen.cursor;
    let _ = writeln!(
        out,
        "cursor {},{} {} {:?}{} · modes {:#x} kitty {}",
        c.col,
        c.row,
        if c.visible { "visible" } else { "hidden" },
        c.shape,
        if c.blinking { " blinking" } else { "" },
        screen.modes.bits,
        screen.modes.kitty_keyboard
    );
    out
}

pub(crate) trait DefaultLook {
    fn default_look() -> Self;
}

impl DefaultLook for Style {
    fn default_look() -> Self {
        Self {
            fg: Color::Default,
            bg: Color::Default,
            underline_color: Color::Default,
            underline: Underline::None,
            attrs: 0,
        }
    }
}
