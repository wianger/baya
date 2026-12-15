//! The sidebar: the decisions waiting, then each folder the host works in
//! with its sessions and shells. Its order is stable: folders by name,
//! sessions newest first by when they began, shells by when they started;
//! nothing moves because something happened in it. The cursor stays on
//! what it is on, not on a row.

use std::collections::BTreeMap;

use core_ports::{TermInfo, TermState, labels};
use core_schema::ids::{SessionId, TermId, UnixMillis};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};

use crate::model::{Conversation, Desk, Effect, Focus, Worker};
use crate::panes::Leaf;
use crate::view::border;

/// What a row of the sidebar is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// A session waiting for a decision, in the group at the top.
    Waiting(SessionId),
    /// A folder, by its key.
    Folder(String),
    Session(SessionId),
    Term(TermId),
}

/// A folder the host works in: sessions whose workspace it is, and shells
/// started in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    /// Its path, as written, without a separator at the end.
    pub key: String,
    /// Its name, with as many parent folders as tell it apart.
    pub label: String,
    pub sessions: Vec<SessionId>,
    /// Terminals of no session shown here.
    pub terms: Vec<TermId>,
    /// Each session's own terminals, shown right under it.
    pub beneath: BTreeMap<SessionId, Vec<TermId>>,
}

impl Folder {
    /// The terminals `term` is shown among: its session's, or the
    /// folder's own.
    #[must_use]
    pub fn among(&self, term: TermId) -> Option<&[TermId]> {
        std::iter::once(&self.terms)
            .chain(self.beneath.values())
            .find(|terms| terms.contains(&term))
            .map(Vec::as_slice)
    }
}

/// How many hex digits of a run's ID name it.
const RUN_SHOWN: usize = 4;

/// `path` without separators at its end, `\` as `/`, so the same folder
/// written either way is one.
#[must_use]
pub fn key(path: &str) -> String {
    let path = path.replace('\\', "/");
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        path
    } else {
        trimmed.to_owned()
    }
}

/// The folder a session works in: its repository for a worktree, else
/// its workspace.
#[must_use]
pub fn home(conversation: &Conversation) -> String {
    let workspace = &conversation.origin.workspace;
    key(workspace
        .source
        .as_ref()
        .map_or(&workspace.path, |s| &s.repo))
}

/// Whether `path` is `folder` or inside it.
fn within(path: &str, folder: &str) -> bool {
    path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/') || folder.ends_with('/'))
}

/// Labels for `keys`: each its last segment, with parents added until no
/// two are the same.
fn labels(keys: &[String]) -> Vec<String> {
    let segments: Vec<Vec<&str>> = keys
        .iter()
        .map(|k| k.split('/').filter(|s| !s.is_empty()).collect())
        .collect();
    let label = |at: usize, depth: usize| -> String {
        let all = &segments[at];
        if all.is_empty() {
            return keys[at].clone();
        }
        all[all.len().saturating_sub(depth)..].join("/")
    };
    (0..keys.len())
        .map(|at| {
            let mut depth = 1;
            loop {
                let mine = label(at, depth);
                let clash = (0..keys.len()).any(|other| other != at && label(other, depth) == mine);
                if !clash || depth >= segments[at].len() {
                    return mine;
                }
                depth += 1;
            }
        })
        .collect()
}

/// A folder's sessions, with when each began, its own shells, and each
/// session's, as found.
type Gathered = (
    Vec<(UnixMillis, SessionId)>,
    Vec<TermId>,
    BTreeMap<SessionId, Vec<TermId>>,
);

impl Desk {
    /// The folders, by name, each with its sessions and shells.
    #[must_use]
    pub fn folders(&self) -> Vec<Folder> {
        let mut by_key: BTreeMap<String, Gathered> = BTreeMap::new();
        for (id, conversation) in &self.sessions {
            by_key
                .entry(home(conversation))
                .or_default()
                .0
                .push((conversation.origin.created_at, *id));
        }
        let session_homes: Vec<String> = by_key.keys().cloned().collect();
        for info in &self.terms {
            if let Some((session, conversation)) = self.owner(info) {
                let at = by_key.entry(home(conversation)).or_default();
                at.2.entry(session).or_default().push(info.id);
                continue;
            }
            let cwd = key(&info.cwd);
            // The deepest folder a session works in that holds it, else
            // its own.
            let folder = session_homes
                .iter()
                .filter(|f| within(&cwd, f))
                .max_by_key(|f| f.len())
                .cloned()
                .unwrap_or(cwd);
            by_key.entry(folder).or_default().1.push(info.id);
        }
        let keys: Vec<String> = by_key.keys().cloned().collect();
        let mut folders: Vec<Folder> = labels(&keys)
            .into_iter()
            .zip(by_key)
            .map(|(label, (key, (mut sessions, mut terms, mut beneath)))| {
                sessions.sort_by(|a, b| b.cmp(a));
                terms.sort();
                for terms in beneath.values_mut() {
                    terms.sort();
                }
                Folder {
                    key,
                    label,
                    sessions: sessions.into_iter().map(|(_, id)| id).collect(),
                    terms,
                    beneath,
                }
            })
            .collect();
        folders.sort_by(|a, b| {
            a.label
                .to_lowercase()
                .cmp(&b.label.to_lowercase())
                .then_with(|| a.key.cmp(&b.key))
        });
        folders
    }

    /// The session shown here that `info` belongs to, if any: by the
    /// labels Collie wrote on it, on this data directory.
    #[must_use]
    pub fn owner(&self, info: &TermInfo) -> Option<(SessionId, &Conversation)> {
        let labels::Scope::Ours(Some(association)) =
            labels::scope(&self.root.to_string_lossy(), &info.labels)
        else {
            return None;
        };
        let session = association.session;
        Some((session, self.sessions.get(&session)?))
    }

    /// Sessions waiting for a decision, the one that runs out first first.
    #[must_use]
    pub fn waiting_sessions(&self) -> Vec<SessionId> {
        let mut waiting: Vec<(UnixMillis, SessionId)> = self
            .sessions
            .iter()
            .filter_map(|(id, c)| Some((c.asking()?.context.expires_at, *id)))
            .collect();
        waiting.sort();
        waiting.into_iter().map(|(_, id)| id).collect()
    }

    /// The sidebar's rows, top to bottom.
    #[must_use]
    pub fn rows(&self) -> Vec<Row> {
        let mut rows: Vec<Row> = self
            .waiting_sessions()
            .into_iter()
            .map(Row::Waiting)
            .collect();
        for folder in self.folders() {
            let folded = self.collapsed.contains(&folder.key);
            rows.push(Row::Folder(folder.key));
            if !folded {
                for session in folder.sessions {
                    rows.push(Row::Session(session));
                    let own = folder.beneath.get(&session).into_iter().flatten();
                    rows.extend(own.copied().map(Row::Term));
                }
                rows.extend(folder.terms.into_iter().map(Row::Term));
            }
        }
        rows
    }

    /// Where the sidebar's cursor is: on its row, or where its row was.
    #[must_use]
    pub fn side_row(&self, rows: &[Row]) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        Some(
            self.side
                .as_ref()
                .and_then(|side| rows.iter().position(|r| r == side))
                .unwrap_or_else(|| self.side_at.min(rows.len() - 1)),
        )
    }

    fn side_to(&mut self, rows: &[Row], at: usize) {
        if let Some(row) = rows.get(at) {
            self.side = Some(row.clone());
            self.side_at = at;
        }
    }

    /// The folder the sidebar's cursor is in, or the focused session's:
    /// where a new shell starts.
    #[must_use]
    pub fn folder_here(&self) -> Option<String> {
        let of_session = |id: &SessionId| self.sessions.get(id).map(home);
        if self.focus == Focus::Sidebar {
            let folders = self.folders();
            let folder_of = |pick: &dyn Fn(&Folder) -> bool| {
                folders.iter().find(|f| pick(f)).map(|f| f.key.clone())
            };
            return match self.side.as_ref()? {
                Row::Folder(key) => Some(key.clone()),
                Row::Session(id) | Row::Waiting(id) => of_session(id),
                Row::Term(term) => folder_of(&|f: &Folder| f.among(*term).is_some()),
            };
        }
        match self.panes.leaf() {
            Leaf::Conversation(id) | Leaf::Changes(id) => of_session(&id),
            Leaf::Terminal(term) => self
                .terms
                .iter()
                .find(|t| t.id == term)
                .map(|t| key(&t.cwd)),
            Leaf::Empty => None,
        }
    }

    pub(crate) fn sidebar_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let rows = self.rows();
        let Some(at) = self.side_row(&rows) else {
            if key.code == KeyCode::Esc {
                self.keys_to_pane();
            }
            return Vec::new();
        };
        let last = rows.len() - 1;
        // Whether the cursor is on its row, or where a row that went was:
        // then a step down lands on the row now there.
        let on = self.side.as_ref().is_none_or(|side| *side == rows[at]);
        let at = if on { at } else { self.side_at };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.side_to(&rows, at.saturating_sub(1).min(last));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.side_to(&rows, if on { at + 1 } else { at }.min(last));
            }
            KeyCode::Home | KeyCode::Char('g') => self.side_to(&rows, 0),
            KeyCode::End | KeyCode::Char('G') => self.side_to(&rows, last),
            KeyCode::Esc => self.keys_to_pane(),
            // What the cursor was on went: nothing opens in its place
            // until the cursor moves.
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l' | ' ') if on => {
                self.side_to(&rows, at);
                return self.open_row(&rows[at], key.code == KeyCode::Enter);
            }
            KeyCode::Left | KeyCode::Char('h') if on => {
                if let Row::Folder(folder) = &rows[at] {
                    self.collapsed.insert(folder.clone());
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// Opens what `row` is: a session or shell in the focused pane, or a
    /// folder folded or unfolded. `to_keys`: the pane takes the keys.
    fn open_row(&mut self, row: &Row, to_keys: bool) -> Vec<Effect> {
        match row {
            Row::Folder(folder) => {
                if !self.collapsed.remove(folder) {
                    self.collapsed.insert(folder.clone());
                }
                return Vec::new();
            }
            Row::Waiting(id) => {
                self.chosen = true;
                self.panes.show(Leaf::Conversation(*id));
                self.focus = Focus::Decision;
                return Vec::new();
            }
            Row::Session(id) => {
                self.chosen = true;
                self.panes.show(Leaf::Conversation(*id));
                if to_keys {
                    self.focus = Focus::Input;
                }
            }
            Row::Term(term) => {
                self.chosen = true;
                self.panes.show(Leaf::Terminal(*term));
                if to_keys {
                    self.focus = Focus::Shell;
                }
            }
        }
        if !to_keys {
            self.focus = Focus::Sidebar;
        }
        Vec::new()
    }
}

/// What a terminal is called: what its shell runs now, if anything, then
/// the title its program set, else its name, else its command line.
#[must_use]
pub fn term_name(info: &TermInfo) -> String {
    let called = if !info.title.trim().is_empty() {
        info.title.trim().to_owned()
    } else if let Some(name) = &info.name {
        name.clone()
    } else if info.argv.is_empty() {
        "shell".to_owned()
    } else {
        info.argv.join(" ")
    };
    match info.foreground.as_ref().filter(|f| Some(f.pid) != info.pid) {
        Some(running) if !called.starts_with(&running.name) => {
            format!("{} · {called}", running.name)
        }
        _ => called,
    }
}

/// A session's mark: what it is doing, as a symbol and a colour, so it
/// reads without colour too.
#[must_use]
pub fn mark(conversation: &Conversation) -> (&'static str, Color) {
    if conversation.gone {
        ("⌫", Color::DarkGray)
    } else if conversation.asking().is_some() {
        ("!", Color::Yellow)
    } else if conversation.running().is_some() {
        ("●", Color::Green)
    } else if conversation.interrupted() {
        ("×", Color::Red)
    } else if conversation.worker == Worker::Stopped {
        ("·", Color::DarkGray)
    } else {
        ("○", Color::Gray)
    }
}

/// The name of each session in `ids`, and what tells it apart from the
/// rest, never cut: its run and sample, or a short ID where two read the
/// same.
fn session_names(desk: &Desk, ids: &[SessionId]) -> BTreeMap<SessionId, (String, String)> {
    let titles: Vec<String> = ids
        .iter()
        .map(|id| {
            let title = desk.sessions[id].title();
            if title.is_empty() {
                "(untitled)".to_owned()
            } else {
                title
            }
        })
        .collect();
    ids.iter()
        .zip(&titles)
        .map(|(id, title)| {
            let conversation = &desk.sessions[id];
            // A member of a parallel run: its run, shortly, and which
            // sample it is.
            let apart = match &conversation.origin.run {
                Some(member) => format!(
                    " · run {}/{}",
                    &member.text()[..RUN_SHOWN],
                    u16::from(member.ordinal) + 1
                ),
                None if titles.iter().filter(|t| *t == title).count() > 1 => {
                    format!(" · {}", short(*id))
                }
                None => String::new(),
            };
            (*id, (title.clone(), apart))
        })
        .collect()
}

/// A session's ID as shown when its name is not enough: its last four hex
/// digits, the random part.
#[must_use]
pub fn short(id: SessionId) -> String {
    core_schema::hex::hex(&id.0[14..])
}

/// Draws the sidebar in `area`.
pub(crate) fn draw(frame: &mut Frame, desk: &Desk, area: Rect) {
    let focused = desk.focus == Focus::Sidebar;
    let waiting = desk.waiting_sessions().len();
    let title = if waiting > 0 {
        format!(" Collie · {waiting} waiting ")
    } else {
        " Collie ".to_owned()
    };
    let block = Block::bordered().title(title).border_style(border(focused));
    let rows = desk.rows();
    if rows.is_empty() {
        let text = if desk.scanned {
            format!(
                "No sessions or shells yet.\n\n{} t starts a shell.",
                desk.prefix_label()
            )
        } else {
            "Reading sessions…".to_owned()
        };
        frame.render_widget(Paragraph::new(text).dim().block(block), area);
        return;
    }
    let room = usize::from(block.inner(area).width);
    let folders = desk.folders();
    let mut items = Vec::new();
    // The waiting group has a heading of its own.
    if waiting > 0 {
        items.push(ListItem::new(
            Line::from("Waiting").fg(Color::Yellow).bold(),
        ));
    }
    items.extend(
        rows.iter()
            .map(|row| ListItem::new(line(desk, &folders, row, room))),
    );
    let at = desk.side_row(&rows).map(|at| at + usize::from(waiting > 0));
    let mut state = ListState::default().with_selected(if focused { at } else { None });
    frame.render_stateful_widget(
        List::new(items)
            .block(block)
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
        area,
        &mut state,
    );
}

/// `row` in `room` cells.
fn line(desk: &Desk, folders: &[Folder], row: &Row, room: usize) -> Line<'static> {
    let shown = |leaf: Leaf, name: Span<'static>| {
        if desk.panes.is_visible(leaf) {
            name.underlined()
        } else {
            name
        }
    };
    match row {
        Row::Waiting(id) => {
            let c = &desk.sessions[id];
            let left = c
                .asking()
                .and_then(|a| crate::view::left(desk.now, a.context.expires_at))
                .unwrap_or_default();
            let title =
                crate::wrap::head(&c.title(), room.saturating_sub(3 + left.chars().count()));
            Line::from(vec![
                Span::styled("! ", Style::new().fg(Color::Yellow)),
                Span::raw(title),
                Span::raw(format!(" {left}")).dim(),
            ])
        }
        Row::Folder(key) => {
            let folder = folders.iter().find(|f| f.key == *key);
            let label = folder.map_or(key.as_str(), |f| f.label.as_str());
            // Folded: how much is in it.
            let (arrow, count) = if desk.collapsed.contains(key) {
                let count = folder.map_or(0, |f| {
                    f.sessions.len()
                        + f.terms.len()
                        + f.beneath.values().map(Vec::len).sum::<usize>()
                });
                ("▸ ", format!(" {count}"))
            } else {
                ("▾ ", String::new())
            };
            Line::from(vec![
                Span::raw(arrow).dim(),
                Span::raw(crate::wrap::head(
                    label,
                    room.saturating_sub(2 + count.len()),
                ))
                .bold(),
                Span::raw(count).dim(),
            ])
        }
        Row::Session(id) => {
            let folder = folders.iter().find(|f| f.sessions.contains(id));
            let names = session_names(desk, folder.map_or(&[][..], |f| &f.sessions));
            let c = &desk.sessions[id];
            let (mark, color) = mark(c);
            let (title, apart) = names
                .get(id)
                .cloned()
                .unwrap_or_else(|| (c.title(), String::new()));
            let left = room.saturating_sub(4 + apart.chars().count());
            Line::from(vec![
                Span::raw("  "),
                Span::styled(format!("{mark} "), Style::new().fg(color)),
                shown(
                    Leaf::Conversation(*id),
                    Span::raw(crate::wrap::head(&title, left)),
                ),
                Span::raw(apart).dim(),
            ])
        }
        Row::Term(term) => term_line(desk, folders, *term, room),
    }
}

/// A terminal's row: under its session if it is one's.
fn term_line(desk: &Desk, folders: &[Folder], term: TermId, room: usize) -> Line<'static> {
    let info = desk.terms.iter().find(|t| t.id == term);
    let color = match info.map(|i| &i.state) {
        Some(TermState::Live) => Color::Green,
        _ => Color::DarkGray,
    };
    let mut name = info.map_or_else(|| format!("terminal {}", term.0), term_name);
    // Two that read the same: told apart by their IDs.
    let among = folders.iter().find_map(|f| f.among(term));
    let same = among.map_or(0, |terms| {
        terms
            .iter()
            .filter_map(|t| desk.terms.iter().find(|i| i.id == *t))
            .filter(|i| term_name(i) == name)
            .count()
    });
    // A session's own sit under it.
    let indent = if info.and_then(|i| desk.owner(i)).is_some() {
        "    "
    } else {
        "  "
    };
    if same > 1 {
        name = format!("{name} #{}", term.0);
    }
    if let Some(TermState::Finished(exit)) = info.map(|i| &i.state) {
        name = format!("{name} · {}", exit.reason);
    }
    let name = Span::raw(crate::wrap::head(
        &name,
        room.saturating_sub(indent.len() + 2),
    ));
    let name = if desk.panes.is_visible(Leaf::Terminal(term)) {
        name.underlined()
    } else {
        name
    };
    Line::from(vec![
        Span::raw(indent),
        Span::styled("$ ", Style::new().fg(color)),
        name,
    ])
}
