//! The terminals pane: the host's terminals, and the one watched, drawn
//! from its engine's screen.

use core_ports::{TermInfo, TermState};
use core_schema::term::{self, CellWidth, TermSnapshot};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};

use crate::model::{Desk, Focus};
use crate::view::border;

/// What a terminal is called: what its shell runs now, if anything, then
/// the title its program set, else its name, else its command line.
fn name(info: &TermInfo) -> String {
    let called = called(info);
    match info.foreground.as_ref().filter(|f| Some(f.pid) != info.pid) {
        Some(running) if !called.starts_with(&running.name) => {
            format!("{} · {called}", running.name)
        }
        _ => called,
    }
}

fn called(info: &TermInfo) -> String {
    if !info.title.trim().is_empty() {
        info.title.trim().to_owned()
    } else if let Some(name) = &info.name {
        name.clone()
    } else if info.argv.is_empty() {
        "shell".to_owned()
    } else {
        info.argv.join(" ")
    }
}

pub(crate) fn list(frame: &mut Frame, desk: &Desk, area: Rect) {
    let mut items: Vec<ListItem> = desk
        .terms
        .iter()
        .map(|info| {
            let name = name(info);
            let (mark, color) = match &info.state {
                TermState::Live => ("●", Color::Green),
                TermState::Finished(_) => ("·", Color::DarkGray),
            };
            let watched = desk.shell.as_ref().is_some_and(|s| s.term == info.id);
            let state = match (&info.state, &info.status) {
                (TermState::Finished(exit), _) => match exit.code {
                    Some(code) if code != 0 => format!(" · {} {code}", exit.reason),
                    _ => format!(" · {}", exit.reason),
                },
                (TermState::Live, Some(status)) => format!(" · {status}"),
                (TermState::Live, None) => String::new(),
            };
            // The marker column and the indent come off the width.
            let room = usize::from(area.width.saturating_sub(2)).saturating_sub(3);
            let place = crate::wrap::tail(
                &info.cwd,
                room.saturating_sub(unicode_width::UnicodeWidthStr::width(state.as_str()))
                    .max(8),
            );
            let detail = format!("  {place}{state}");
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(format!("{mark} "), Style::new().fg(color)),
                    if watched {
                        Span::styled(name, Style::new().bold())
                    } else {
                        Span::raw(name)
                    },
                ]),
                Line::from(detail).dim(),
            ])
        })
        .collect();
    items.push(ListItem::new(Line::from("+ new shell").fg(Color::Cyan)));
    let title = match &desk.terms_unavailable {
        Some(_) => " Terminals · unavailable ",
        None => " Terminals ",
    };
    let list = List::new(items)
        .block(
            Block::bordered()
                .title(title)
                .border_style(border(desk.focus == Focus::Terminals)),
        )
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol(Line::from("▌").fg(Color::Cyan));
    let mut state = ListState::default().with_selected(Some(desk.term_cursor));
    frame.render_stateful_widget(list, area, &mut state);
}

/// Draws the watched terminal; the cells its screen may take, if any.
pub(crate) fn pane(frame: &mut Frame, desk: &Desk, area: Rect) -> Option<(u16, u16)> {
    let focused = desk.focus == Focus::Shell;
    let Some(shell) = &desk.shell else {
        let text = match &desk.terms_unavailable {
            Some(why) => format!("The terminals cannot be reached: {why}"),
            None => "Choose a terminal, or start a shell.".to_owned(),
        };
        frame.render_widget(
            Paragraph::new(text)
                .dim()
                .block(Block::bordered().border_style(border(false))),
            area,
        );
        return None;
    };
    let title = desk
        .terms
        .iter()
        .find(|t| t.id == shell.term)
        .map_or_else(String::new, |t| format!(" {} ", name(t)));
    let mut block = Block::bordered().title(title).border_style(border(focused));
    if let Some(why) = &shell.ended {
        block = block.title_bottom(Line::from(format!(" {why} ")).fg(Color::Red));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if let Some(screen) = &shell.screen {
        paint(frame.buffer_mut(), inner, screen);
        crate::outer::paint(frame.buffer_mut(), inner, screen, &shell.images);
        let cursor = screen.cursor;
        if focused
            && shell.ended.is_none()
            && cursor.visible
            && cursor.col < inner.width
            && cursor.row < inner.height
        {
            frame.set_cursor_position(Position::new(inner.x + cursor.col, inner.y + cursor.row));
        }
    }
    // A pane squeezed to no cells has no size to give the terminal: it
    // keeps the one it has until the pane is wide and tall enough again.
    (inner.width > 0 && inner.height > 0).then_some((inner.width, inner.height))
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
    if s.underline != term::Underline::None {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    style
}

/// Paints `screen` into `area`, its top-left corner first; what does not
/// fit is cut.
pub fn paint(buffer: &mut Buffer, area: Rect, screen: &TermSnapshot) {
    let styles: std::collections::HashMap<_, _> = screen
        .styles
        .iter()
        .map(|entry| (entry.id, style(&entry.style)))
        .collect();
    for (y, row) in screen.lines.iter().enumerate() {
        let Ok(y) = u16::try_from(y) else { break };
        if y >= area.height {
            break;
        }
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
