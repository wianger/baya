//! A terminal's pane, drawn from its engine's screen.

use core_ports::{TermInfo, TermState};
use core_schema::term::{self, CellWidth, CursorShape, TermSnapshot};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::Line;
use ratatui::widgets::Block;

use core_schema::ids::TermId;

use crate::model::Desk;
use crate::view::border;

pub(crate) fn pane(
    frame: &mut Frame,
    desk: &Desk,
    term: TermId,
    area: Rect,
    focused: bool,
) -> Option<(u16, u16)> {
    let info = desk.terms.iter().find(|t| t.id == term);
    let title = info.map_or_else(
        || format!(" terminal {} ", term.0),
        |t| format!(" {} ", crate::sidebar::term_name(t)),
    );
    let mut block = Block::bordered().title(title).border_style(border(focused));
    let shell = desk.screens.get(&term);
    let ended = match (info, shell) {
        (None, _) if desk.terms_unavailable.is_some() => {
            Some("the terminals cannot be reached".to_owned())
        }
        (None, _) => Some(if desk.terms_listed {
            "this terminal is gone".to_owned()
        } else {
            "not listed yet".to_owned()
        }),
        (
            Some(TermInfo {
                state: TermState::Finished(exit),
                ..
            }),
            _,
        ) => Some(match exit.code {
            Some(code) if code != 0 => format!("{} {code}", exit.reason),
            _ => exit.reason.clone(),
        }),
        (Some(_), Some(shell)) => shell.ended.clone(),
        (Some(_), None) => None,
    };
    if let Some(why) = &ended {
        block = block.title_bottom(Line::from(format!(" {why} ")).fg(Color::Red));
    } else if shell.is_some_and(|s| s.silent && !s.drawn && s.again.is_none()) {
        block = block.title_bottom(
            Line::from(" printed nothing yet · Enter uses it as it is ").fg(Color::Yellow),
        );
    }
    let copying = desk.copying.as_ref().filter(|c| c.term == term);
    if let Some(copying) = copying {
        let mut said = match &copying.typing {
            Some((backward, text)) => format!(" {}{text}▏ ", if *backward { '?' } else { '/' }),
            None if copying.searching() => " searching… ".to_owned(),
            None => format!(" copy · {} newer · q: back to live ", copying.newer),
        };
        if let Some(note) = &copying.said {
            said = format!(" {note}{said}");
        }
        block = block.title_bottom(Line::from(said).fg(Color::Yellow));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if let Some(copying) = copying {
        paint_copying(frame.buffer_mut(), inner, copying);
    } else if let Some(screen) = shell.and_then(|s| s.screen.as_ref()) {
        let shell = shell.expect("its screen");
        paint(frame.buffer_mut(), inner, screen);
        crate::outer::paint(frame.buffer_mut(), inner, screen, &shell.images);
        let cursor = screen.cursor;
        if focused
            && ended.is_none()
            && cursor.visible
            && cursor.col < inner.width
            && cursor.row < inner.height
        {
            frame.set_cursor_position(Position::new(inner.x + cursor.col, inner.y + cursor.row));
        }
    }
    // A pane squeezed to no cells has no size to give the terminal: it
    // keeps the one it has until the pane is wide and tall enough again.
    (inner.width > 0 && inner.height > 0 && shell.is_some()).then_some((inner.width, inner.height))
}

fn color(c: term::Color) -> Color {
    match c {
        term::Color::Default => Color::Reset,
        term::Color::Indexed(i) => Color::Indexed(i),
        term::Color::Rgb([r, g, b]) => Color::Rgb(r, g, b),
    }
}

fn style(s: &term::Style) -> Style {
    let mut style = Style::new().fg(color(s.fg)).bg(color(s.bg));
    let attrs = [
        (term::Style::BOLD, Modifier::BOLD),
        (term::Style::FAINT, Modifier::DIM),
        (term::Style::ITALIC, Modifier::ITALIC),
        (term::Style::BLINK, Modifier::SLOW_BLINK),
        (term::Style::INVERSE, Modifier::REVERSED),
        (term::Style::INVISIBLE, Modifier::HIDDEN),
        (term::Style::STRIKETHROUGH, Modifier::CROSSED_OUT),
    ];
    for (bit, modifier) in attrs {
        if s.attrs & bit != 0 {
            style = style.add_modifier(modifier);
        }
    }
    // Double, curly, dotted and dashed are drawn as a plain underline:
    // the outer terminal is told no more.
    if s.underline != term::Underline::None {
        style = style.add_modifier(Modifier::UNDERLINED);
        if s.underline_color != term::Color::Default {
            style = style.underline_color(color(s.underline_color));
        }
    }
    style
}

/// Paints `screen` into `area`, its top-left corner first; what does not
/// fit is cut.
pub fn paint(buffer: &mut Buffer, area: Rect, screen: &TermSnapshot) {
    let styles = styles_of(&screen.styles);
    for (y, row) in screen.lines.iter().enumerate() {
        let Ok(y) = u16::try_from(y) else { break };
        if y >= area.height {
            break;
        }
        paint_row(buffer, area, y, row, &styles);
    }
}

type Styles = std::collections::HashMap<core_schema::ids::StyleId, Style>;

fn styles_of(entries: &[term::StyleEntry]) -> Styles {
    entries
        .iter()
        .map(|entry| (entry.id, style(&entry.style)))
        .collect()
}

/// Paints copy mode's view: its rows from the frozen screen and the
/// history held, the cursor's cell shown reversed.
pub fn paint_copying(buffer: &mut Buffer, area: Rect, copying: &crate::copying::Copying) {
    for y in 0..area.height.min(copying.height()) {
        let id = copying.top + u64::from(y);
        if let Some((row, styles)) = copying.row(id) {
            paint_row(buffer, area, y, row, &styles_of(styles));
        }
        if let Some(cols) = copying.selected(id) {
            for x in cols.start..cols.end.min(area.width) {
                if let Some(cell) = buffer.cell_mut((area.x + x, area.y + y)) {
                    let style = cell.style().add_modifier(Modifier::REVERSED);
                    cell.set_style(style);
                }
            }
        }
        for (cols, current) in copying.matched(id) {
            for x in cols.start..cols.end.min(area.width) {
                if let Some(cell) = buffer.cell_mut((area.x + x, area.y + y)) {
                    let style = if current {
                        Style::default().fg(Color::Black).bg(Color::Yellow)
                    } else {
                        cell.style()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::UNDERLINED | Modifier::BOLD)
                    };
                    cell.set_style(style);
                }
            }
        }
        // The cursor stands out from a selection too.
        if id == copying.cursor.0
            && copying.cursor.1 < area.width
            && let Some(cell) = buffer.cell_mut((area.x + copying.cursor.1, area.y + y))
        {
            cell.set_style(Style::default().fg(Color::Black).bg(Color::Yellow));
        }
    }
}

/// Paints `row` as line `y` of `area`.
fn paint_row(buffer: &mut Buffer, area: Rect, y: u16, row: &term::Row, styles: &Styles) {
    {
        let mut x: u16 = 0;
        'row: for run in &row.runs {
            let cell_style = styles.get(&run.cell.style).copied().unwrap_or_default();
            let width: u16 = match run.cell.width {
                CellWidth::Narrow | CellWidth::WrapPad => 1,
                CellWidth::Wide => 2,
            };
            for _ in 0..run.count {
                if x + width > area.width {
                    // Nothing after a cell that does not fit has a place.
                    break 'row;
                }
                let symbol = if run.cell.grapheme.is_empty() {
                    " "
                } else {
                    run.cell.grapheme.as_str()
                };
                if let Some(cell) = buffer.cell_mut((area.x + x, area.y + y)) {
                    cell.set_symbol(symbol).set_style(cell_style);
                }
                if width == 2
                    && let Some(cell) = buffer.cell_mut((area.x + x + 1, area.y + y))
                {
                    cell.set_diff_option(ratatui::buffer::CellDiffOption::Skip);
                }
                x += width;
            }
        }
    }
}

/// The cursor style a program asked for, as the outer terminal is told it
/// (DECSCUSR): a hollow block as a block, which it cannot draw; `None`,
/// its own default.
#[must_use]
pub fn cursor_style(style: Option<(CursorShape, bool)>) -> &'static str {
    use CursorShape::{Bar, Block, BlockHollow, Underline};
    match style {
        None => "\x1b[0 q",
        Some((Block | BlockHollow, true)) => "\x1b[1 q",
        Some((Block | BlockHollow, false)) => "\x1b[2 q",
        Some((Underline, true)) => "\x1b[3 q",
        Some((Underline, false)) => "\x1b[4 q",
        Some((Bar, true)) => "\x1b[5 q",
        Some((Bar, false)) => "\x1b[6 q",
    }
}
