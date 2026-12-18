//! The desk's commands, in one table: the keys after the prefix, the
//! sheet that lists and runs them by name, and the hints the footer
//! draws all come from it, so none can say what another does not do.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};

use crate::input::Input;
use crate::layout::{Split, Toward};
use crate::model::{Desk, Effect, Focus, Worker};
use crate::panes::Leaf;
use crate::view::border;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Go(Toward),
    Grow(Toward),
    Split(Split),
    Close,
    Zoom,
    NewTab,
    NextTab,
    PreviousTab,
    Sidebar,
    ToggleSidebar,
    Search,
    Changes,
    NewShell,
    Mouse,
    Copy,
    Export,
    SendKey,
    NewSession,
    Starts,
    Import,
    Rename,
    Resume,
    Stop,
    Delete,
    Waiting,
    Troubles,
    Dismiss,
    CopySavedPath,
    CopyOrphans,
    ForgetOrphans,
    RetryCleanups,
    Commands,
    Quit,
}

/// A key after the prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chord {
    Char(char),
    Key(KeyCode),
}

#[derive(Debug)]
pub struct Entry {
    pub command: Command,
    /// The keys after the prefix that run it, the first shown.
    pub chords: &'static [Chord],
    pub name: &'static str,
    /// Shown in the prefix's hints.
    pub hint: Option<&'static str>,
}

use Chord::{Char, Key};

pub const TABLE: &[Entry] = &[
    Entry {
        command: Command::Go(Toward::Left),
        chords: &[Key(KeyCode::Left), Char('h')],
        name: "Focus the pane to the left",
        hint: Some("←↓↑→ focus"),
    },
    Entry {
        command: Command::Go(Toward::Down),
        chords: &[Key(KeyCode::Down), Char('j')],
        name: "Focus the pane below",
        hint: None,
    },
    Entry {
        command: Command::Go(Toward::Up),
        chords: &[Key(KeyCode::Up), Char('k')],
        name: "Focus the pane above",
        hint: None,
    },
    Entry {
        command: Command::Go(Toward::Right),
        chords: &[Key(KeyCode::Right), Char('l')],
        name: "Focus the pane to the right",
        hint: None,
    },
    Entry {
        command: Command::Split(Split::Columns),
        chords: &[Char('|'), Char('%')],
        name: "Split the pane: a new one to the right",
        hint: Some("| split"),
    },
    Entry {
        command: Command::Split(Split::Rows),
        chords: &[Char('-'), Char('"')],
        name: "Split the pane: a new one below",
        hint: Some("- split"),
    },
    Entry {
        command: Command::Close,
        chords: &[Char('x')],
        name: "Close the pane (what it shows goes on running)",
        hint: Some("x close"),
    },
    Entry {
        command: Command::Zoom,
        chords: &[Char('z')],
        name: "Zoom the pane, or unzoom",
        hint: Some("z zoom"),
    },
    Entry {
        command: Command::Grow(Toward::Left),
        chords: &[Char('H')],
        name: "Move the divider left",
        hint: Some("HJKL size"),
    },
    Entry {
        command: Command::Grow(Toward::Down),
        chords: &[Char('J')],
        name: "Move the divider down",
        hint: None,
    },
    Entry {
        command: Command::Grow(Toward::Up),
        chords: &[Char('K')],
        name: "Move the divider up",
        hint: None,
    },
    Entry {
        command: Command::Grow(Toward::Right),
        chords: &[Char('L')],
        name: "Move the divider right",
        hint: None,
    },
    Entry {
        command: Command::NewTab,
        chords: &[Char('c')],
        name: "Open a tab",
        hint: Some("c tab"),
    },
    Entry {
        command: Command::NextTab,
        chords: &[Char('n')],
        name: "Next tab (1–9 goes to one)",
        hint: Some("n/p tabs"),
    },
    Entry {
        command: Command::PreviousTab,
        chords: &[Char('p')],
        name: "Previous tab",
        hint: None,
    },
    Entry {
        command: Command::Sidebar,
        chords: &[Char('s')],
        name: "Go to the sidebar",
        hint: Some("s sidebar"),
    },
    Entry {
        command: Command::ToggleSidebar,
        chords: &[Char('b')],
        name: "Show or hide the sidebar",
        hint: None,
    },
    Entry {
        command: Command::NewShell,
        chords: &[Char('t')],
        name: "This session's shell, or a new one in this folder",
        hint: Some("t shell"),
    },
    Entry {
        command: Command::Mouse,
        chords: &[Char('m')],
        name: "Mouse on or off (off, the terminal selects on its own)",
        hint: None,
    },
    Entry {
        command: Command::Export,
        chords: &[Char('E')],
        name: "Save the terminal's text to a file and open it in your editor",
        hint: None,
    },
    Entry {
        command: Command::SendKey,
        chords: &[],
        name: "Send the next key to the program, whatever it is",
        hint: None,
    },
    Entry {
        command: Command::Copy,
        chords: &[Char('['), Key(KeyCode::PageUp)],
        name: "Copy mode: read back through the terminal and copy",
        hint: None,
    },
    Entry {
        command: Command::NewSession,
        chords: &[Char('a')],
        name: "Start a session: an agent in a folder",
        hint: Some("a new"),
    },
    Entry {
        command: Command::Starts,
        chords: &[Char('A')],
        name: "Starts that failed: send again, edit as new or let go",
        hint: None,
    },
    Entry {
        command: Command::Import,
        chords: &[Char('i')],
        name: "Import a session an agent keeps itself",
        hint: None,
    },
    Entry {
        command: Command::Rename,
        chords: &[Char('r')],
        name: "Rename the session",
        hint: None,
    },
    Entry {
        command: Command::Resume,
        chords: &[Char('R')],
        name: "Resume the session's agent",
        hint: None,
    },
    Entry {
        command: Command::Stop,
        chords: &[Char('S')],
        name: "Stop the session's agent (the session stays)",
        hint: None,
    },
    Entry {
        command: Command::Delete,
        chords: &[Char('D')],
        name: "Delete the session",
        hint: None,
    },
    Entry {
        command: Command::Search,
        chords: &[Char('f')],
        name: "Search every session",
        hint: None,
    },
    Entry {
        command: Command::Changes,
        chords: &[Char('g')],
        name: "Show the session's changes",
        hint: None,
    },
    Entry {
        command: Command::Waiting,
        chords: &[Char('o')],
        name: "Go to the decision that runs out first",
        hint: None,
    },
    Entry {
        command: Command::Troubles,
        chords: &[Char('e')],
        name: "Show what went wrong",
        hint: None,
    },
    Entry {
        command: Command::Dismiss,
        chords: &[Char('.')],
        name: "Dismiss the trouble shown",
        hint: None,
    },
    Entry {
        command: Command::RetryCleanups,
        chords: &[],
        name: "See to deleted sessions' shells again",
        hint: None,
    },
    Entry {
        command: Command::CopySavedPath,
        chords: &[],
        name: "Copy the path of the file last saved",
        hint: None,
    },
    Entry {
        command: Command::CopyOrphans,
        chords: &[],
        name: "Copy the text kept from deleted sessions",
        hint: None,
    },
    Entry {
        command: Command::ForgetOrphans,
        chords: &[],
        name: "Let go of the text kept from deleted sessions",
        hint: None,
    },
    Entry {
        command: Command::Commands,
        chords: &[Char('?'), Char(':')],
        name: "List every command",
        hint: Some("? all"),
    },
    Entry {
        command: Command::Quit,
        chords: &[Char('q')],
        name: "Quit (sessions and shells go on)",
        hint: Some("q quit"),
    },
];

/// A chord as written: `h`, `←`, `|`.
#[must_use]
pub fn chord_label(chord: Chord) -> String {
    match chord {
        Char(c) => c.to_string(),
        Key(KeyCode::Left) => "←".to_owned(),
        Key(KeyCode::Right) => "→".to_owned(),
        Key(KeyCode::Up) => "↑".to_owned(),
        Key(KeyCode::Down) => "↓".to_owned(),
        Key(other) => format!("{other:?}"),
    }
}

fn entry_of(key: KeyEvent) -> Option<&'static Entry> {
    let chord = match key.code {
        KeyCode::Char(c) => Char(c),
        code => Key(code),
    };
    TABLE.iter().find(|e| e.chords.contains(&chord))
}

/// The command list, while it is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Commands {
    pub query: Input,
    pub cursor: usize,
}

impl Commands {
    /// The entries whose names have every word of the query.
    #[must_use]
    pub fn matching(&self) -> Vec<&'static Entry> {
        let query = self.query.text().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        TABLE
            .iter()
            .filter(|e| {
                let name = e.name.to_lowercase();
                words.iter().all(|w| name.contains(w))
            })
            .collect()
    }
}

impl Desk {
    /// The prefix as written: `Ctrl+B`.
    #[must_use]
    pub fn prefix_label(&self) -> String {
        format!("Ctrl+{}", self.prefix.to_ascii_uppercase())
    }

    pub(crate) fn is_prefix(&self, key: KeyEvent) -> bool {
        key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(self.prefix)
    }

    /// Why `command` cannot run now, if it cannot.
    #[must_use]
    pub fn unavailable(&self, command: Command) -> Option<String> {
        let panes = self.panes.tab().tree.panes().len();
        let session = self.selected();
        let worker = session
            .and_then(|s| self.sessions.get(&s))
            .map(|c| c.worker);
        let fixed = match command {
            Command::Grow(_) | Command::Zoom if panes < 2 => Some("one pane only"),
            Command::NextTab | Command::PreviousTab if self.panes.tabs.len() < 2 => {
                Some("one tab only")
            }
            Command::Changes
            | Command::Rename
            | Command::Resume
            | Command::Stop
            | Command::Delete
                if worker.is_none() =>
            {
                Some("no session in this pane")
            }
            Command::Waiting if self.waiting_sessions().is_empty() => Some("no decision waits"),
            Command::NewShell if self.starting.is_some() => Some("a shell is starting"),
            Command::Copy | Command::Export
                if self
                    .focused_term()
                    .and_then(|t| self.screen_of(t))
                    .is_none() =>
            {
                Some("no terminal screen in this pane")
            }
            Command::SendKey
                if self
                    .focused_term()
                    .and_then(|t| self.screens.get(&t))
                    .is_none_or(|s| !s.drawn || s.ended.is_some() || s.again.is_some()) =>
            {
                Some("no program runs in this pane")
            }
            Command::NewShell if self.terms_unavailable.is_some() => {
                Some("the terminals cannot be reached")
            }
            Command::Dismiss if self.strip().is_none() => Some("nothing to dismiss"),
            Command::Starts if !self.has_failed_starts() => Some("no start failed"),
            Command::CopySavedPath if self.saved_path.is_none() => Some("nothing saved yet"),
            Command::RetryCleanups if self.lifecycle.cleanups.is_empty() => {
                Some("every deleted session's shells are seen to")
            }
            Command::CopyOrphans | Command::ForgetOrphans if !self.has_orphans() => {
                Some("no text is kept from deleted sessions")
            }
            Command::Stop if worker != Some(Worker::Live) => Some("its agent is not running"),
            Command::Stop if session.is_some_and(|s| self.lifecycle.stopping.contains(&s)) => {
                Some("its agent is stopping")
            }
            Command::Resume | Command::Delete if worker != Some(Worker::Stopped) => {
                Some("its agent runs: stop it first")
            }
            Command::Resume if session.is_some_and(|s| self.lifecycle.resuming.contains(&s)) => {
                Some("it is resuming")
            }
            _ => None,
        };
        if let Some(why) = fixed {
            return Some(why.to_owned());
        }
        match command {
            Command::NewSession | Command::Import => self.cannot_start(),
            Command::Rename | Command::Resume | Command::Delete | Command::RetryCleanups => {
                self.host_unavailable()
            }
            _ => None,
        }
    }

    /// Runs `command`; why it cannot, as a trouble, when it cannot.
    pub fn run(&mut self, command: Command) -> Vec<Effect> {
        // Another command answers a warning to quit.
        if command != Command::Quit {
            self.commanded = true;
        }
        if let Some(why) = self.unavailable(command) {
            self.trouble(format!("cannot do that now: {why}"));
            return Vec::new();
        }
        let session = self.selected();
        match command {
            Command::NewSession => return self.open_new(),
            Command::Starts => self.open_starts(),
            Command::RetryCleanups => return self.retry_cleanups(),
            Command::CopySavedPath => return self.copy_saved_path(),
            Command::Import => return self.open_import(),
            // Available only with a session in the pane.
            Command::Rename | Command::Resume | Command::Stop | Command::Delete => {
                let Some(session) = session else {
                    return Vec::new();
                };
                match command {
                    Command::Rename => self.open_rename(session),
                    Command::Resume => return self.resume(session),
                    Command::Stop => return self.stop(session),
                    _ => self.open_delete(session),
                }
            }
            Command::Go(toward) => self.go(toward),
            Command::Grow(toward) => {
                self.panes.resize(toward);
            }
            Command::Split(split) => {
                self.panes.split(split);
                self.keys_to_pane();
            }
            Command::Close => {
                self.panes.close();
                self.keys_to_pane();
            }
            Command::Zoom => self.panes.zoom(),
            Command::NewTab => {
                self.panes.new_tab();
                self.keys_to_pane();
            }
            Command::NextTab | Command::PreviousTab => {
                self.panes.turn(command == Command::NextTab);
                self.keys_to_pane();
            }
            Command::Sidebar => {
                self.sidebar = true;
                self.focus = Focus::Sidebar;
            }
            Command::ToggleSidebar => {
                self.sidebar = !self.sidebar;
                if !self.sidebar && self.focus == Focus::Sidebar {
                    self.keys_to_pane();
                }
            }
            Command::Search => self.open_search(),
            Command::Changes => return self.open_changes(),
            Command::NewShell => {
                return match self.panes.leaf() {
                    Leaf::Conversation(s) | Leaf::Changes(s)
                        if self.focus != Focus::Sidebar && self.sessions.contains_key(&s) =>
                    {
                        self.session_shell(s)
                    }
                    _ => self.new_shell(),
                };
            }
            Command::Waiting => self.go_to_waiting(),
            Command::Troubles => self.open_troubles(),
            Command::Dismiss => {
                self.dismiss();
            }
            Command::CopyOrphans => {
                self.note = Some(
                    "Copied, if the terminal passes it on; it stays kept until let go.".to_owned(),
                );
                return vec![Effect::Copy(self.orphans_text())];
            }
            Command::ForgetOrphans => self.forget_orphans(),
            Command::Commands => {
                self.open_sheet(Focus::Commands);
                self.commands = Some(Commands::default());
            }
            Command::Quit => self.leave(),
            Command::Copy => return self.enter_copy(false),
            Command::Mouse => return self.toggle_mouse(),
            Command::Export => return self.export_focused(),
            Command::SendKey => {
                self.sending = true;
                self.note = Some("The next key goes to the program as it is.".to_owned());
            }
        }
        Vec::new()
    }

    /// Focus toward `toward`: the next pane that way; left of the panes
    /// is the sidebar, and right of it the panes.
    fn go(&mut self, toward: Toward) {
        if self.focus == Focus::Sidebar {
            if toward == Toward::Right {
                self.keys_to_pane();
            }
            return;
        }
        if self.focus.is_sheet() {
            return;
        }
        if self.panes.go(toward) {
            self.keys_to_pane();
        } else if toward == Toward::Left {
            self.sidebar = true;
            self.focus = Focus::Sidebar;
        }
    }

    /// The key after the prefix.
    pub(crate) fn prefixed_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        // The prefix twice: the prefix itself, to the terminal.
        if self.is_prefix(key) {
            return self.shell_key(key);
        }
        if let KeyCode::Char(digit @ '1'..='9') = key.code {
            let index = digit as usize - '1' as usize;
            if self.panes.go_tab(index) {
                self.keys_to_pane();
            } else {
                self.trouble(format!("there is no tab {digit}"));
            }
            return Vec::new();
        }
        if key.code == KeyCode::Esc {
            return Vec::new();
        }
        if let Some(entry) = entry_of(key) {
            // Paging up, copy mode starts a page up.
            if entry.command == Command::Copy && key.code == KeyCode::PageUp {
                return self.enter_copy(true);
            }
            return self.run(entry.command);
        }
        let label = match key.code {
            KeyCode::Char(c) => c.to_string(),
            code => format!("{code:?}"),
        };
        self.trouble(format!(
            "{} {label} does nothing; {} ? lists what does",
            self.prefix_label(),
            self.prefix_label()
        ));
        Vec::new()
    }

    pub(crate) fn commands_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(commands) = &mut self.commands else {
            self.close_sheet();
            return Vec::new();
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let count = commands.matching().len();
        match key.code {
            KeyCode::Esc => {
                self.commands = None;
                self.close_sheet();
            }
            KeyCode::Up => commands.cursor = commands.cursor.saturating_sub(1),
            KeyCode::Down => commands.cursor = (commands.cursor + 1).min(count.saturating_sub(1)),
            KeyCode::Enter => {
                let Some(entry) = commands.matching().get(commands.cursor).copied() else {
                    return Vec::new();
                };
                self.commands = None;
                self.close_sheet();
                return self.run(entry.command);
            }
            KeyCode::Char('j') if ctrl => {}
            _ => {
                commands.query.key(key);
                commands.cursor = 0;
            }
        }
        Vec::new()
    }

    /// The hints the prefix offers, as `(keys, what)`.
    #[must_use]
    pub fn prefix_hints(&self) -> Vec<(String, String)> {
        TABLE
            .iter()
            .filter_map(|e| {
                let hint = e.hint?;
                let (keys, what) = hint.split_once(' ')?;
                Some((keys.to_owned(), what.to_owned()))
            })
            .collect()
    }
}

/// The sheet: every command matching what is typed, with its keys, and
/// why it cannot run now when it cannot.
pub(crate) fn draw(frame: &mut Frame, desk: &Desk, commands: &Commands, area: Rect) {
    let block = Block::bordered()
        .title(" Commands · type to find · Enter runs · Esc closes ")
        .border_style(border(true));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 2 {
        return;
    }
    let [query, list] = ratatui::layout::Layout::vertical([
        ratatui::layout::Constraint::Length(1),
        ratatui::layout::Constraint::Fill(1),
    ])
    .areas(inner);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw("› ").fg(Color::Cyan),
            Span::raw(commands.query.text().to_owned()),
        ])),
        query,
    );
    let col = u16::try_from(unicode_width::UnicodeWidthStr::width(commands.query.text()))
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    if col < query.width {
        frame.set_cursor_position((query.x + col, query.y));
    }
    let prefix = desk.prefix_label();
    let items: Vec<ListItem> = commands
        .matching()
        .into_iter()
        .map(|entry| {
            let keys = entry
                .chords
                .iter()
                .map(|c| chord_label(*c))
                .collect::<Vec<_>>()
                .join(" ");
            let keys = if entry.chords.is_empty() {
                " ".repeat(prefix.chars().count() + 6)
            } else {
                format!("{prefix} {keys:<4} ")
            };
            let mut spans = vec![Span::raw(keys).fg(Color::Cyan), Span::raw(entry.name)];
            let mut style = Style::new();
            if let Some(why) = desk.unavailable(entry.command) {
                spans.push(Span::raw(format!(" · {why}")));
                style = style.dim();
            }
            ListItem::new(Line::from(spans).style(style))
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(Paragraph::new("No command has those words.").dim(), list);
        return;
    }
    let mut state = ListState::default().with_selected(Some(commands.cursor));
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
        list,
        &mut state,
    );
}
