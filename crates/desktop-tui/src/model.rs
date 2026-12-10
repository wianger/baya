//! The desktop's state and what keys and the feed do to it. Pure: it
//! never touches the terminal, the disk or a worker; what should happen
//! outside comes back as [`Effect`]s.

use std::collections::{BTreeMap, BTreeSet};

use core_ports::SessionOrigin;
use core_ports::{TermInfo, TermState};
use core_reducer::keys::{self, Key, Mods};
use core_reducer::{LiveOutcome, PendingApproval, Session, SessionView, TimelineItem, TurnStatus};
use core_schema::event::{Event, StateField, StateKey};
use core_schema::ids::TermId;
use core_schema::ids::{SessionId, ToolCallId, TurnId, UnixMillis};
use core_schema::live::LiveBody;
use core_schema::term::TermSnapshot;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::feed::Update;
use crate::input::Input;
use crate::shells::News;

/// Where keys go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Sessions,
    Timeline,
    Input,
    /// The list of terminals.
    Terminals,
    /// The attached terminal: every key but Ctrl+] goes to it.
    Shell,
}

/// What the desktop shows beside its list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Agents,
    Terminals,
}

/// The terminal being watched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    pub term: TermId,
    /// Its screen, once its engine has one.
    pub screen: Option<TermSnapshot>,
    /// Why it can no longer be watched, once it cannot.
    pub ended: Option<String>,
}

/// Whether a session's worker can be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Worker {
    /// None runs: the log is all there is.
    Stopped,
    /// One runs; the desktop is still catching up with it.
    Joining,
    Live,
}

/// Something to be done outside the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Starts a turn, or queues `text` for the next one.
    Prompt {
        session: SessionId,
        text: String,
    },
    /// Adds `text` to the running `turn`.
    Steer {
        session: SessionId,
        turn: TurnId,
        text: String,
    },
    Cancel {
        session: SessionId,
        turn: TurnId,
    },
    Resolve {
        session: SessionId,
        approval: PendingApproval,
        option: String,
    },
    /// The session's live text fell out of step: follow it afresh.
    Resync(SessionId),
    /// Puts `text` on the clipboard.
    Copy(String),
    /// Watches `term` in the shell pane.
    Attach(TermId),
    /// Starts a shell and watches it.
    RunShell,
    /// Types into the watched terminal.
    ShellInput(Vec<u8>),
}

/// One session as the desktop holds it.
#[derive(Debug)]
pub struct Tab {
    pub origin: SessionOrigin,
    reduced: Session,
    /// The reduced view, rebuilt whenever the session changes.
    pub view: SessionView,
    pub worker: Worker,
    /// When anything last happened in it, as far as the desktop knows.
    pub touched: UnixMillis,
    pub input: Input,
    /// The timeline item under the cursor; `None` follows the newest.
    pub cursor: Option<usize>,
    /// Tool calls, terminals and thoughts shown in full.
    pub unfolded: BTreeSet<Fold>,
}

/// What can be folded.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fold {
    Tool(ToolCallId),
    /// A message's thoughts.
    Thinking(core_schema::ids::MessageId),
    Terminal(core_schema::ids::AgentTermId),
}

impl Tab {
    fn new(origin: SessionOrigin, reduced: Session, touched: UnixMillis) -> Self {
        let view = reduced.view();
        Self {
            origin,
            reduced,
            view,
            worker: Worker::Stopped,
            touched,
            input: Input::default(),
            cursor: None,
            unfolded: BTreeSet::new(),
        }
    }

    /// The session's title, or what it was first asked.
    #[must_use]
    pub fn title(&self) -> String {
        if let Some(StateField::Title(title)) = self.view.state.get(&StateKey::Title)
            && !title.trim().is_empty()
        {
            return title.trim().to_owned();
        }
        self.view
            .timeline
            .iter()
            .find_map(|item| match item {
                TimelineItem::Message(m) if m.role == core_schema::event::Role::User => {
                    m.blocks.iter().find_map(|b| match &b.content {
                        core_schema::event::BlockContent::Text(t) if !t.trim().is_empty() => {
                            Some(t.lines().next().unwrap_or_default().trim().to_owned())
                        }
                        _ => None,
                    })
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn running(&self) -> Option<TurnId> {
        match self.view.turn {
            TurnStatus::Running(turn) => Some(turn),
            TurnStatus::Idle { .. } => None,
        }
    }

    /// The approval waiting longest.
    #[must_use]
    pub fn asking(&self) -> Option<&PendingApproval> {
        self.view.pending_approvals.first()
    }

    fn refresh(&mut self) {
        self.view = self.reduced.view();
        if let Some(cursor) = self.cursor
            && cursor >= self.view.timeline.len()
        {
            self.cursor = self.view.timeline.len().checked_sub(1);
        }
    }

    fn fold_at(&self, index: usize) -> Option<Fold> {
        match self.view.timeline.get(index)? {
            TimelineItem::Event(Event::ToolCallUpsert(call)) => Some(Fold::Tool(call.id.clone())),
            TimelineItem::Event(Event::TerminalUpsert(term)) => {
                Some(Fold::Terminal(term.id.clone()))
            }
            TimelineItem::Message(m)
                if m.blocks.iter().any(|b| {
                    matches!(b.content, core_schema::event::BlockContent::Thinking(_))
                }) =>
            {
                Some(Fold::Thinking(m.id.clone()))
            }
            _ => None,
        }
    }

    #[must_use]
    pub fn is_unfolded(&self, fold: &Fold) -> bool {
        self.unfolded.contains(fold)
    }
}

/// The whole desktop.
#[derive(Debug)]
pub struct Desk {
    pub tabs: BTreeMap<SessionId, Tab>,
    pub selected: Option<SessionId>,
    pub focus: Focus,
    pub pane: Pane,
    /// The host's terminals, by ID.
    pub terms: Vec<TermInfo>,
    /// Why the terminals cannot be listed, while they cannot.
    pub terms_unavailable: Option<String>,
    /// The terminal list's cursor; one past the last is "new shell".
    pub term_cursor: usize,
    pub shell: Option<Shell>,
    /// What went wrong lately, newest last.
    pub troubles: Vec<String>,
    pub quit: bool,
}

/// How many troubles are kept.
const TROUBLES: usize = 3;

impl Default for Desk {
    fn default() -> Self {
        Self {
            tabs: BTreeMap::new(),
            selected: None,
            focus: Focus::Sessions,
            pane: Pane::Agents,
            terms: Vec::new(),
            terms_unavailable: None,
            term_cursor: 0,
            shell: None,
            troubles: Vec::new(),
            quit: false,
        }
    }
}

impl Desk {
    /// The sessions as listed: those asking for a decision first, then
    /// running ones, then the rest; most recently touched first in each.
    #[must_use]
    pub fn order(&self) -> Vec<SessionId> {
        let mut ids: Vec<(u8, std::cmp::Reverse<UnixMillis>, SessionId)> = self
            .tabs
            .iter()
            .map(|(id, tab)| {
                let rank = if tab.asking().is_some() {
                    0
                } else if tab.running().is_some() {
                    1
                } else {
                    2
                };
                (rank, std::cmp::Reverse(tab.touched), *id)
            })
            .collect();
        ids.sort();
        ids.into_iter().map(|(_, _, id)| id).collect()
    }

    #[must_use]
    pub fn tab(&self) -> Option<&Tab> {
        self.selected.and_then(|id| self.tabs.get(&id))
    }

    fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.selected.and_then(|id| self.tabs.get_mut(&id))
    }

    pub fn trouble(&mut self, what: String) {
        if self.troubles.len() == TROUBLES {
            self.troubles.remove(0);
        }
        self.troubles.push(what);
    }

    /// Takes in what the feed said at `now`.
    pub fn update(&mut self, update: Update, now: UnixMillis) -> Vec<Effect> {
        match update {
            Update::Loaded(loaded) => {
                let session = loaded.origin.session;
                let reduced = loaded
                    .events
                    .into_iter()
                    .fold(Session::default(), Session::reduce);
                let touched = loaded.touched;
                self.tabs
                    .insert(session, Tab::new(loaded.origin, reduced, touched));
                if self.selected.is_none() {
                    self.selected = self.order().first().copied();
                }
            }
            Update::Removed(session) => {
                self.tabs.remove(&session);
                if self.selected == Some(session) {
                    self.selected = self.order().first().copied();
                }
            }
            Update::Live { session, .. } => {
                if let Some(tab) = self.tabs.get_mut(&session) {
                    tab.worker = Worker::Joining;
                }
            }
            Update::CaughtUp(session) => {
                if let Some(tab) = self.tabs.get_mut(&session) {
                    tab.worker = Worker::Live;
                }
            }
            Update::Stopped(session) => {
                if let Some(tab) = self.tabs.get_mut(&session) {
                    tab.worker = Worker::Stopped;
                }
            }
            Update::Said { session, body } => {
                let Some(tab) = self.tabs.get_mut(&session) else {
                    return Vec::new();
                };
                let reduced = std::mem::take(&mut tab.reduced);
                tab.reduced = match *body {
                    LiveBody::Event(event) => reduced.reduce(event),
                    body => {
                        let (reduced, outcome) = reduced.apply_live(body);
                        if let LiveOutcome::NeedSnapshot(_) = outcome {
                            tab.reduced = reduced;
                            tab.refresh();
                            return vec![Effect::Resync(session)];
                        }
                        reduced
                    }
                };
                tab.touched = now;
                tab.refresh();
            }
            Update::Trouble(what) => self.trouble(what),
        }
        Vec::new()
    }

    /// Takes in a key.
    pub fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if self.focus == Focus::Shell {
            return self.shell_key(key);
        }
        match key.code {
            KeyCode::Char('t') if ctrl => {
                (self.pane, self.focus) = match self.pane {
                    Pane::Agents => (Pane::Terminals, Focus::Terminals),
                    Pane::Terminals => (Pane::Agents, Focus::Sessions),
                };
                return Vec::new();
            }
            KeyCode::Char('q') if ctrl => {
                self.quit = true;
                return Vec::new();
            }
            KeyCode::Char('c') if ctrl => return self.cancel(),
            KeyCode::Tab | KeyCode::BackTab if self.pane == Pane::Terminals => {
                if self.shell.as_ref().is_some_and(|s| s.ended.is_none()) {
                    self.focus = Focus::Shell;
                }
                return Vec::new();
            }
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Sessions => Focus::Timeline,
                    Focus::Timeline => Focus::Input,
                    _ => Focus::Sessions,
                };
                return Vec::new();
            }
            KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Sessions => Focus::Input,
                    Focus::Timeline => Focus::Sessions,
                    _ => Focus::Timeline,
                };
                return Vec::new();
            }
            KeyCode::Char(digit @ '1'..='9')
                if self.pane == Pane::Agents && (alt || self.focus != Focus::Input) =>
            {
                if let Some(effects) = self.decide(digit) {
                    return effects;
                }
            }
            _ => {}
        }
        match self.focus {
            Focus::Sessions => self.sessions_key(key),
            Focus::Timeline => self.timeline_key(key),
            Focus::Input => self.input_key(key),
            Focus::Terminals => self.terminals_key(key),
            Focus::Shell => self.shell_key(key),
        }
    }

    /// Text pasted into the terminal.
    pub fn paste(&mut self, text: &str) -> Vec<Effect> {
        if self.focus == Focus::Shell {
            let modes = self.modes();
            return vec![Effect::ShellInput(keys::paste(text, modes))];
        }
        if let Some(tab) = self.tab_mut() {
            tab.input.insert_str(text);
            self.focus = Focus::Input;
        }
        Vec::new()
    }

    fn cancel(&mut self) -> Vec<Effect> {
        let Some(tab) = self.tab() else {
            return Vec::new();
        };
        match tab.running() {
            Some(turn) => vec![Effect::Cancel {
                session: tab.origin.session,
                turn,
            }],
            None => Vec::new(),
        }
    }

    /// Picks option `digit` of the approval waiting longest.
    fn decide(&mut self, digit: char) -> Option<Vec<Effect>> {
        let tab = self.tab()?;
        let approval = tab.asking()?;
        let index = usize::try_from(digit.to_digit(10)?).ok()?.checked_sub(1)?;
        let option = approval.context.options.get(index)?;
        Some(vec![Effect::Resolve {
            session: tab.origin.session,
            approval: approval.clone(),
            option: option.id.clone(),
        }])
    }

    fn sessions_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let order = self.order();
        let at = self
            .selected
            .and_then(|id| order.iter().position(|o| *o == id));
        let pick = |at: Option<usize>| at.and_then(|i| order.get(i).copied());
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = pick(at.map(|i| i.saturating_sub(1)).or(Some(0))).or(self.selected);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let next = at.map_or(0, |i| (i + 1).min(order.len().saturating_sub(1)));
                self.selected = pick(Some(next)).or(self.selected);
            }
            KeyCode::Home | KeyCode::Char('g') => self.selected = order.first().copied(),
            KeyCode::End | KeyCode::Char('G') => self.selected = order.last().copied(),
            KeyCode::Enter if self.selected.is_some() => self.focus = Focus::Input,
            _ => {}
        }
        Vec::new()
    }

    fn timeline_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(tab) = self.tab_mut() else {
            return Vec::new();
        };
        let last = tab.view.timeline.len().checked_sub(1);
        let Some(last) = last else {
            return Vec::new();
        };
        let at = tab.cursor.unwrap_or(last);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => tab.cursor = Some(at.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => {
                tab.cursor = (at < last).then_some(at + 1);
            }
            KeyCode::PageUp => tab.cursor = Some(at.saturating_sub(10)),
            KeyCode::PageDown => tab.cursor = (at + 10 < last).then_some(at + 10),
            KeyCode::Home | KeyCode::Char('g') => tab.cursor = Some(0),
            KeyCode::End | KeyCode::Char('G') | KeyCode::Esc => tab.cursor = None,
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(fold) = tab.fold_at(at)
                    && !tab.unfolded.remove(&fold)
                {
                    tab.unfolded.insert(fold);
                }
            }
            KeyCode::Char('y') => {
                if let Some(item) = tab.view.timeline.get(at) {
                    return vec![Effect::Copy(crate::text::copy(item))];
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn input_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let focus = &mut self.focus;
        let Some(tab) = self.selected.and_then(|id| self.tabs.get_mut(&id)) else {
            return Vec::new();
        };
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => *focus = Focus::Timeline,
            // A new line: Shift+Enter where the terminal tells it apart,
            // Ctrl+J everywhere.
            KeyCode::Enter if shift => tab.input.insert('\n'),
            KeyCode::Char('j') if ctrl => tab.input.insert('\n'),
            KeyCode::Enter => {
                let text = tab.input.text().trim().to_owned();
                if text.is_empty() {
                    return Vec::new();
                }
                let session = tab.origin.session;
                let effect = match tab.running() {
                    Some(turn) if !alt => Effect::Steer {
                        session,
                        turn,
                        text,
                    },
                    _ => Effect::Prompt { session, text },
                };
                tab.input.clear();
                tab.cursor = None;
                return vec![effect];
            }
            _ => tab.input.key(key),
        }
        Vec::new()
    }

    /// The modes of the watched terminal's screen.
    fn modes(&self) -> core_schema::term::TermModes {
        self.shell.as_ref().and_then(|s| s.screen.as_ref()).map_or(
            core_schema::term::TermModes {
                bits: 0,
                kitty_keyboard: 0,
            },
            |screen| screen.modes,
        )
    }

    fn terminals_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let last = self.terms.len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.term_cursor = self.term_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.term_cursor = (self.term_cursor + 1).min(last);
            }
            KeyCode::Home | KeyCode::Char('g') => self.term_cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.term_cursor = last,
            KeyCode::Enter => {
                let Some(info) = self.terms.get(self.term_cursor) else {
                    return vec![Effect::RunShell];
                };
                // A finished terminal has nothing to watch; the list says
                // how it ended.
                if !Self::is_live(info) {
                    return Vec::new();
                }
                let term = info.id;
                self.focus = Focus::Shell;
                if self
                    .shell
                    .as_ref()
                    .is_some_and(|s| s.term == term && s.ended.is_none())
                {
                    return Vec::new();
                }
                self.shell = Some(Shell {
                    term,
                    screen: None,
                    ended: None,
                });
                return vec![Effect::Attach(term)];
            }
            _ => {}
        }
        Vec::new()
    }

    fn shell_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char(']' | '5')) {
            self.focus = Focus::Terminals;
            return Vec::new();
        }
        if self.shell.as_ref().is_none_or(|s| s.ended.is_some()) {
            return Vec::new();
        }
        match terminal_key(key) {
            Some((key, mods)) => vec![Effect::ShellInput(keys::encode(key, mods, self.modes()))],
            None => Vec::new(),
        }
    }

    /// Takes in what the terminals said.
    pub fn terms_news(&mut self, news: News) -> Vec<Effect> {
        match news {
            News::Listed(mut all) => {
                all.sort_by_key(|t| t.id);
                self.terms = all;
                self.terms_unavailable = None;
            }
            News::Changed(info) => match self.terms.binary_search_by_key(&info.id, |t| t.id) {
                Ok(at) => self.terms[at] = info,
                Err(at) => self.terms.insert(at, info),
            },
            News::Removed(id) => self.terms.retain(|t| t.id != id),
            News::Unavailable(why) => self.terms_unavailable = Some(why),
            News::Started(info) => {
                let term = info.id;
                if let Err(at) = self.terms.binary_search_by_key(&term, |t| t.id) {
                    self.terms.insert(at, info);
                }
                self.term_cursor = self.terms.iter().position(|t| t.id == term).unwrap_or(0);
                self.focus = Focus::Shell;
                self.shell = Some(Shell {
                    term,
                    screen: None,
                    ended: None,
                });
                return vec![Effect::Attach(term)];
            }
            News::Failed(why) => self.trouble(why),
            News::Detached { term, why } => {
                if let Some(shell) = self.shell.as_mut().filter(|s| s.term == term) {
                    shell.ended = Some(why);
                    if self.focus == Focus::Shell {
                        self.focus = Focus::Terminals;
                    }
                }
            }
            // The engine's business: the screen comes as `screen`.
            News::Output(..) | News::Resized { .. } => {}
        }
        self.term_cursor = self.term_cursor.min(self.terms.len());
        Vec::new()
    }

    /// The watched terminal's screen now.
    pub fn screen(&mut self, term: TermId, screen: TermSnapshot) {
        if let Some(shell) = self.shell.as_mut().filter(|s| s.term == term) {
            shell.screen = Some(screen);
        }
    }

    /// Whether `info` still runs.
    #[must_use]
    pub fn is_live(info: &TermInfo) -> bool {
        matches!(info.state, TermState::Live)
    }
}

/// A key as a terminal program gets it; `None` for keys it never sees.
fn terminal_key(key: KeyEvent) -> Option<(Key, Mods)> {
    let m = key.modifiers;
    let mut mods = Mods {
        shift: m.contains(KeyModifiers::SHIFT),
        alt: m.contains(KeyModifiers::ALT),
        ctrl: m.contains(KeyModifiers::CONTROL),
        meta: m.contains(KeyModifiers::SUPER) || m.contains(KeyModifiers::META),
    };
    let key = match key.code {
        KeyCode::Char(c) => Key::Char {
            text: c.to_string(),
        },
        KeyCode::Enter => Key::Enter,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => {
            mods.shift = true;
            Key::Tab
        }
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Esc => Key::Escape,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Insert => Key::Insert,
        KeyCode::Delete => Key::Delete,
        KeyCode::F(n) => Key::Function { n },
        _ => return None,
    };
    Some((key, mods))
}
