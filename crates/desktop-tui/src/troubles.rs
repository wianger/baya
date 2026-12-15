//! What went wrong, kept as a history: each trouble belongs to what it is
//! about, shows once in the strip above the footer while that is in view,
//! and stays in the sheet (Ctrl+B e) until the desk closes. A trouble said
//! again is counted, not repeated; one that went away is marked so.

use core_schema::ids::{SessionId, TermId, UnixMillis};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState};

use crate::model::{Desk, Effect, Focus};
use crate::panes::Leaf;
use crate::view::border;

/// What a trouble is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The desk itself, or nothing in particular: always in view.
    Desk,
    Session(SessionId),
    Term(TermId),
    /// The host's terminals as a whole: listing and starting them.
    Terminals,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trouble {
    pub scope: Scope,
    pub text: String,
    /// How many times it was said.
    pub count: u32,
    /// When it was last said.
    pub at: UnixMillis,
    /// It showed in the strip, or its sheet was opened since.
    pub seen: bool,
    /// What it was about is right again.
    pub over: bool,
}

/// How many troubles are kept.
const HISTORY: usize = 100;

impl Desk {
    /// Something went wrong with the desk as a whole.
    pub fn trouble(&mut self, text: String) {
        self.trouble_in(Scope::Desk, text);
    }

    /// Something went wrong with what `scope` names.
    pub fn trouble_in(&mut self, scope: Scope, text: String) {
        let count = match self
            .troubles
            .iter()
            .position(|t| t.scope == scope && t.text == text)
        {
            Some(at) => self.troubles.remove(at).count + 1,
            None => 1,
        };
        if self.troubles.len() == HISTORY {
            self.troubles.remove(0);
        }
        self.troubles.push(Trouble {
            scope,
            text,
            count,
            at: self.now,
            seen: false,
            over: false,
        });
    }

    /// What `scope` names is right again: its troubles are over.
    pub fn recovered(&mut self, scope: Scope) {
        for trouble in self.troubles.iter_mut().filter(|t| t.scope == scope) {
            trouble.over = true;
            trouble.seen = true;
        }
    }

    /// Whether what `scope` names is in view.
    fn in_view(&self, scope: Scope) -> bool {
        match scope {
            Scope::Desk | Scope::Terminals => true,
            Scope::Session(id) => {
                self.panes.is_visible(Leaf::Conversation(id))
                    || self.panes.is_visible(Leaf::Changes(id))
            }
            Scope::Term(term) => self.panes.is_visible(Leaf::Terminal(term)),
        }
    }

    /// The trouble the strip shows: the newest not yet seen whose subject
    /// is in view.
    #[must_use]
    pub fn strip(&self) -> Option<&Trouble> {
        self.troubles
            .iter()
            .rev()
            .find(|t| !t.seen && !t.over && self.in_view(t.scope))
    }

    /// How many troubles are not yet seen.
    #[must_use]
    pub fn unseen(&self) -> usize {
        self.troubles.iter().filter(|t| !t.seen && !t.over).count()
    }

    /// The strip's trouble is read: it goes from the strip, and stays in
    /// the sheet.
    pub(crate) fn dismiss(&mut self) -> bool {
        let Some(at) = self
            .troubles
            .iter()
            .rposition(|t| !t.seen && !t.over && self.in_view(t.scope))
        else {
            return false;
        };
        self.troubles[at].seen = true;
        true
    }

    pub(crate) fn open_troubles(&mut self) {
        self.open_sheet(Focus::Troubles);
        self.troubles_at = 0;
    }

    pub(crate) fn troubles_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let last = self.troubles.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => {
                for trouble in &mut self.troubles {
                    trouble.seen = true;
                }
                self.close_sheet();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.troubles_at = self.troubles_at.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.troubles_at = (self.troubles_at + 1).min(last);
            }
            KeyCode::Enter | KeyCode::Char('y')
                if !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                let newest = self.troubles.len().checked_sub(1 + self.troubles_at);
                if let Some(trouble) = newest.and_then(|at| self.troubles.get(at)) {
                    return vec![Effect::Copy(trouble.text.clone())];
                }
            }
            _ => {}
        }
        Vec::new()
    }
}

/// When `at` was, as minutes or hours before `now`.
pub(crate) fn ago(now: UnixMillis, at: UnixMillis) -> String {
    let seconds = now.0.saturating_sub(at.0) / 1000;
    match seconds {
        0..60 => "now".to_owned(),
        60..3600 => format!("{}m ago", seconds / 60),
        _ => format!("{}h ago", seconds / 3600),
    }
}

/// The sheet: every trouble kept, newest first, wrapped whole.
pub(crate) fn draw(frame: &mut Frame, desk: &Desk, area: Rect) {
    let block = Block::bordered()
        .title(" Troubles · Enter copies · Esc closes ")
        .border_style(border(true));
    let width = block.inner(area).width.saturating_sub(2);
    let items: Vec<ListItem> = desk
        .troubles
        .iter()
        .rev()
        .map(|trouble| {
            let about = match trouble.scope {
                Scope::Desk => String::new(),
                Scope::Session(id) => desk.sessions.get(&id).map_or_else(
                    || "a session gone · ".to_owned(),
                    |c| format!("{} · ", c.title()),
                ),
                Scope::Term(term) => format!("terminal {} · ", term.0),
                Scope::Terminals => "terminals · ".to_owned(),
            };
            let times = if trouble.count > 1 {
                format!(" ×{}", trouble.count)
            } else {
                String::new()
            };
            let state = if trouble.over { " · over" } else { "" };
            let mut lines = vec![
                Line::from(format!(
                    "{about}{}{times}{state}",
                    ago(desk.now, trouble.at)
                ))
                .dim(),
            ];
            let color = if trouble.over {
                Color::Gray
            } else {
                Color::Red
            };
            lines.extend(crate::view::wrap(
                vec![Span::styled(trouble.text.clone(), Style::new().fg(color))],
                width,
            ));
            ListItem::new(lines)
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(
            ratatui::widgets::Paragraph::new("Nothing has gone wrong.")
                .dim()
                .block(block),
            area,
        );
        return;
    }
    let mut state = ListState::default().with_selected(Some(desk.troubles_at));
    frame.render_stateful_widget(
        List::new(items)
            .block(block)
            .highlight_symbol(Line::from("▌").fg(Color::Cyan))
            .highlight_style(Style::new().add_modifier(Modifier::BOLD)),
        area,
        &mut state,
    );
}
