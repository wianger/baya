//! The desktop's state and what keys and the feed do to it. Pure: it
//! never touches the terminal, the disk or a worker; what should happen
//! outside comes back as [`Effect`]s.

use std::collections::{BTreeMap, BTreeSet};

use core_ports::{SearchHit, SessionOrigin, TermInfo, TermState};
use core_reducer::keys::{self, Key, Mods};
use core_reducer::{LiveOutcome, PendingApproval, Session, SessionView, TimelineItem, TurnStatus};
use core_schema::event::{Event, StateField, StateKey};
use core_schema::ids::TermId;
use core_schema::ids::{SessionId, ToolCallId, TurnId, UnixMillis};
use core_schema::live::LiveBody;
use core_schema::term::TermSnapshot;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::feed::Update;
use crate::input::{Draft, Input};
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
    /// The search box and its hits.
    Search,
    /// A session's changes.
    Changes,
}

/// The most hits a search shows.
pub const SEARCH_LIMIT: u32 = 50;

/// A search through every session's text (`index.db`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Search {
    pub query: Input,
    /// Which search the hits answer; answers to older ones are dropped.
    pub asked: u64,
    pub hits: Vec<SearchHit>,
    pub cursor: usize,
    /// Why there are no hits to show, when it is not that none matched.
    pub unavailable: Option<String>,
}

/// The most files a picker shows.
pub const FILES_LIMIT: usize = 30;

/// The `@` picker over the editor, while a query is typed: the session's
/// files the host finds for it. The last answer stays, narrowed by the
/// host's next, until that comes.
#[derive(Clone, Debug, PartialEq)]
pub struct Picker {
    pub session: SessionId,
    /// The query the hits answer, and the one last asked.
    pub answered: Option<String>,
    pub query: String,
    pub asked: u64,
    /// What names each root, the workspace first.
    pub roots: Vec<String>,
    pub hits: Vec<host_files::Hit>,
    pub complete: bool,
    pub cursor: usize,
}

impl Picker {
    /// What the editor shows for `hit`.
    #[must_use]
    pub fn shown(&self, hit: &host_files::Hit) -> String {
        match self.roots.get(hit.root).filter(|_| hit.root > 0) {
            Some(label) => format!("@{label}/{}", hit.path),
            None => format!("@{}", hit.path),
        }
    }
}

/// Where the session `origin` works: its workspace, then its other folders.
#[must_use]
pub fn roots(origin: &SessionOrigin) -> Vec<std::path::PathBuf> {
    std::iter::once(&origin.workspace.path)
        .chain(&origin.workspace.dirs)
        .map(std::path::PathBuf::from)
        .collect()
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
    /// Where its screen's images go.
    pub images: Vec<crate::outer::ImageCells>,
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
    /// Starts a turn, or queues `draft` for the next one.
    Prompt {
        session: SessionId,
        draft: Draft,
    },
    /// Adds `draft` to the running `turn`.
    Steer {
        session: SessionId,
        turn: TurnId,
        draft: Draft,
    },
    /// Finds the files under `roots` best matching `query`; the answer
    /// comes to [`Desk::files`].
    FindFiles {
        asked: u64,
        roots: Vec<std::path::PathBuf>,
        query: String,
    },
    /// The files under `roots` may have changed: list them afresh.
    ForgetFiles(Vec<std::path::PathBuf>),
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
    /// Searches the index; the answer comes to [`Desk::found`].
    Search {
        asked: u64,
        query: String,
    },
    /// Lists a session's changes; the answer comes to [`Desk::listed`].
    ListChanges {
        asked: u64,
        source: core_schema::collab::ChangesSource,
    },
    /// Reads one file's patch of a listing as of `at`; the answer comes to
    /// [`Desk::patched`].
    ReadPatch {
        asked: u64,
        source: core_schema::collab::ChangesSource,
        at: String,
        path: String,
        from: Option<String>,
    },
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
    /// Lines scrolled inside the cursor's item, from its top, when it is
    /// taller than the pane; the view keeps it within the item.
    pub within: usize,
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
            within: 0,
            unfolded: BTreeSet::new(),
        }
    }

    /// Scrolls `step` lines on inside the cursor's item, or on to the next
    /// item when its end shows; past the last, follows the newest.
    fn page_down(&mut self, at: usize, last: usize, shown: Option<Shown>, step: usize) {
        if self.cursor.is_none() {
            return;
        }
        let reach = shown.map_or(0, |s| s.reach());
        self.within = self.within.min(reach);
        if self.within < reach {
            self.within = (self.within + step.max(1)).min(reach);
        } else {
            self.cursor = (at < last).then_some(at + 1);
            self.within = 0;
        }
    }

    /// Scrolls `step` lines back inside the cursor's item, or into the
    /// previous item from its bottom when its top shows. Following, it
    /// starts from the newest item's bottom.
    fn page_up(&mut self, at: usize, last: usize, shown: Option<Shown>, step: usize) {
        let reach = shown.map_or(0, |s| s.reach());
        if self.cursor.is_none() {
            self.cursor = Some(last);
            self.within = reach;
        }
        self.within = self.within.min(reach);
        if self.within > 0 {
            self.within = self.within.saturating_sub(step.max(1));
        } else if at > 0 {
            self.cursor = Some(at - 1);
            // Its bottom; the view clamps it to the item.
            self.within = usize::MAX;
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
    /// The search, while it is open.
    pub search: Option<Search>,
    /// A session's changes, while they are shown.
    pub changes: Option<crate::changes::Changes>,
    /// The `@` picker, while a query is typed in the editor.
    pub picker: Option<Picker>,
    /// Where the `@` of a query the picker was closed on is: it stays
    /// closed while that query is typed.
    dismissed: Option<(SessionId, usize)>,
    /// The last thing asked outside: answers to older ones are dropped.
    pub(crate) asked: u64,
    /// What went wrong lately, newest last.
    pub troubles: Vec<String>,
    /// How the timeline's cursor item lay at the last frame.
    pub shown: Option<Shown>,
    pub quit: bool,
}

/// How the timeline's cursor item lay when last drawn: the view knows
/// heights, the model asks it through this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub item: usize,
    /// The item's lines.
    pub lines: usize,
    /// The pane's rows.
    pub height: usize,
}

impl Shown {
    /// How far inside the item can scroll: none when it fits.
    #[must_use]
    pub fn reach(&self) -> usize {
        self.lines.saturating_sub(self.height)
    }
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
            search: None,
            changes: None,
            picker: None,
            dismissed: None,
            asked: 0,
            troubles: Vec::new(),
            shown: None,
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
                let mut effects = Vec::new();
                tab.reduced = match *body {
                    LiveBody::Event(event) => {
                        // A turn may have changed the session's files.
                        if let Event::TurnEnded { .. } = event.event {
                            effects.push(Effect::ForgetFiles(roots(&tab.origin)));
                        }
                        reduced.reduce(event)
                    }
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
                return effects;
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
        if self.focus == Focus::Search {
            return self.search_key(key);
        }
        if self.focus == Focus::Changes {
            return self.changes_key(key);
        }
        if self.focus == Focus::Input
            && self.picker.is_some()
            && let Some(effects) = self.picker_key(key)
        {
            return effects;
        }
        match key.code {
            KeyCode::Char('f') if ctrl && self.pane == Pane::Agents => {
                self.search.get_or_insert_with(Search::default);
                self.focus = Focus::Search;
                return Vec::new();
            }
            KeyCode::Char('g') if ctrl && self.pane == Pane::Agents => return self.open_changes(),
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
            KeyCode::Char('c') if ctrl && self.pane == Pane::Agents => return self.cancel(),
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
            Focus::Input => {
                let mut effects = self.input_key(key);
                effects.extend(self.follow_query());
                effects
            }
            Focus::Terminals => self.terminals_key(key),
            Focus::Shell => self.shell_key(key),
            Focus::Search => self.search_key(key),
            Focus::Changes => self.changes_key(key),
        }
    }

    /// Text pasted into the terminal.
    pub fn paste(&mut self, text: &str) -> Vec<Effect> {
        if self.focus == Focus::Shell {
            let modes = self.modes();
            return vec![Effect::ShellInput(keys::paste(text, modes))];
        }
        if self.focus == Focus::Search
            && let Some(search) = &mut self.search
        {
            // A query is one line.
            search
                .query
                .insert_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
            return search.ask();
        }
        if let Some(tab) = self.tab_mut() {
            tab.input.insert_str(text);
            self.focus = Focus::Input;
        }
        self.follow_query()
    }

    /// Opens, follows or closes the picker as the editor's `@` query is
    /// typed, asking for the files of each new query.
    fn follow_query(&mut self) -> Vec<Effect> {
        let query = (self.focus == Focus::Input)
            .then(|| self.tab())
            .flatten()
            .and_then(|tab| Some((tab.origin.session, tab.input.query()?, roots(&tab.origin))));
        let Some((session, query, roots)) = query else {
            self.picker = None;
            self.dismissed = None;
            return Vec::new();
        };
        if self.dismissed == Some((session, query.range.start)) {
            return Vec::new();
        }
        self.dismissed = None;
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.session == session && p.query == query.text)
        {
            return Vec::new();
        }
        self.asked += 1;
        let asked = self.asked;
        let picker = self
            .picker
            .take()
            .filter(|p| p.session == session)
            .unwrap_or(Picker {
                session,
                answered: None,
                query: String::new(),
                asked,
                roots: Vec::new(),
                hits: Vec::new(),
                complete: true,
                cursor: 0,
            });
        self.picker = Some(Picker {
            query: query.text.clone(),
            asked,
            cursor: 0,
            ..picker
        });
        vec![Effect::FindFiles {
            asked,
            roots,
            query: query.text,
        }]
    }

    /// A key while the picker is open: moving through it, picking, or
    /// closing it; `None` for one the editor takes.
    fn picker_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let picker = self.picker.as_mut()?;
        let last = picker.hits.len().saturating_sub(1);
        match key.code {
            KeyCode::Up => picker.cursor = picker.cursor.saturating_sub(1),
            KeyCode::Char('p') if ctrl => picker.cursor = picker.cursor.saturating_sub(1),
            KeyCode::Down => picker.cursor = (picker.cursor + 1).min(last),
            KeyCode::Char('n') if ctrl => picker.cursor = (picker.cursor + 1).min(last),
            KeyCode::Esc => {
                let session = picker.session;
                self.picker = None;
                let at = self
                    .tab()
                    .and_then(|t| t.input.query())
                    .map(|q| q.range.start);
                self.dismissed = at.map(|at| (session, at));
            }
            KeyCode::Tab | KeyCode::Enter
                if !key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                let hit = picker.hits.get(picker.cursor)?.clone();
                let shown = picker.shown(&hit);
                let file = core_schema::prompt::FileRef::Workspace {
                    root: u8::try_from(hit.root).ok()?,
                    path: hit.path,
                };
                let tab = self.tab_mut()?;
                let query = tab.input.query()?;
                tab.input.pick(&query, file, &shown);
                self.picker = None;
            }
            _ => return None,
        }
        Some(Vec::new())
    }

    /// The files found for picker query `asked`, under roots named `roots`.
    pub fn files(&mut self, asked: u64, roots: Vec<String>, found: host_files::Found) {
        let Some(picker) = self.picker.as_mut().filter(|p| p.asked == asked) else {
            return;
        };
        picker.answered = Some(picker.query.clone());
        picker.roots = roots;
        picker.hits = found.hits;
        picker.complete = found.complete;
        picker.cursor = picker.cursor.min(picker.hits.len().saturating_sub(1));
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
        let laid = self.shown;
        let Some(tab) = self.tab_mut() else {
            return Vec::new();
        };
        let last = tab.view.timeline.len().checked_sub(1);
        let Some(last) = last else {
            return Vec::new();
        };
        let at = tab.cursor.unwrap_or(last);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // The cursor's item as last drawn, if it is the one drawn.
        let shown = laid.filter(|s| s.item == at);
        let height = shown.map_or(1, |s| s.height);
        let before = tab.cursor;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => tab.cursor = Some(at.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => {
                tab.cursor = (at < last).then_some(at + 1);
            }
            // A page with two lines kept, or half a page as in less.
            KeyCode::PageDown => tab.page_down(at, last, shown, height.saturating_sub(2)),
            KeyCode::Char('d') if ctrl => tab.page_down(at, last, shown, height / 2),
            KeyCode::PageUp => tab.page_up(at, last, shown, height.saturating_sub(2)),
            KeyCode::Char('u') if ctrl => tab.page_up(at, last, shown, height / 2),
            KeyCode::Home | KeyCode::Char('g') => tab.cursor = Some(0),
            KeyCode::End | KeyCode::Char('G') | KeyCode::Esc => tab.cursor = None,
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(fold) = tab.fold_at(at)
                    && !tab.unfolded.remove(&fold)
                {
                    tab.unfolded.insert(fold);
                }
                tab.within = 0;
            }
            KeyCode::Char('y') => {
                if let Some(item) = tab.view.timeline.get(at) {
                    return vec![Effect::Copy(crate::text::copy(item))];
                }
            }
            _ => {}
        }
        // Another item: its top, unless paging up brought it in from below.
        let paged = matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            || (ctrl && matches!(key.code, KeyCode::Char('d' | 'u')));
        if tab.cursor != before && !paged {
            tab.within = 0;
        }
        Vec::new()
    }

    /// The timeline's cursor item as the view laid it out last.
    pub fn laid_out(&mut self, shown: Option<Shown>) {
        self.shown = shown;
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
                if tab.input.text().trim().is_empty() && tab.input.mentions().is_empty() {
                    return Vec::new();
                }
                let session = tab.origin.session;
                let draft = tab.input.take();
                let effect = match tab.running() {
                    Some(turn) if !alt => Effect::Steer {
                        session,
                        turn,
                        draft,
                    },
                    _ => Effect::Prompt { session, draft },
                };
                tab.cursor = None;
                return vec![effect];
            }
            _ => tab.input.key(key),
        }
        Vec::new()
    }

    fn search_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(search) = &mut self.search else {
            self.focus = Focus::Sessions;
            return Vec::new();
        };
        match key.code {
            KeyCode::Char('q') if ctrl => self.quit = true,
            KeyCode::Esc => {
                self.search = None;
                self.focus = Focus::Sessions;
            }
            KeyCode::Up => search.cursor = search.cursor.saturating_sub(1),
            KeyCode::Down => {
                search.cursor = (search.cursor + 1).min(search.hits.len().saturating_sub(1));
            }
            KeyCode::Enter => {
                let Some(hit) = search.hits.get(search.cursor).cloned() else {
                    return Vec::new();
                };
                self.open_hit(&hit);
            }
            // A query is one line.
            KeyCode::Char('j') if ctrl => {}
            _ => {
                let before = search.query.text().to_owned();
                search.query.key(key);
                if search.query.text() != before {
                    return search.ask();
                }
            }
        }
        Vec::new()
    }

    /// Shows the message `hit` found, in its session's timeline.
    fn open_hit(&mut self, hit: &SearchHit) {
        let Some(tab) = self.tabs.get_mut(&hit.session) else {
            return self.trouble("that session is no longer on this host".to_owned());
        };
        tab.cursor = tab
            .view
            .timeline
            .iter()
            .position(|item| matches!(item, TimelineItem::Message(m) if m.id == hit.message));
        self.selected = Some(hit.session);
        self.focus = Focus::Timeline;
        self.search = None;
    }

    /// What was typed for `session` and sent was not taken (`why`): it
    /// goes back into that session's input, before anything typed since,
    /// so nothing typed is lost.
    pub fn unsent(&mut self, session: SessionId, draft: Draft, why: &str) {
        if let Some(tab) = self.tabs.get_mut(&session) {
            tab.input.put_back(draft);
        }
        self.trouble(format!("not sent, back in the input: {why}"));
    }

    /// The answer to search `asked`.
    pub fn found(&mut self, asked: u64, hits: Result<Vec<SearchHit>, String>) {
        let Some(search) = self.search.as_mut().filter(|s| s.asked == asked) else {
            return;
        };
        match hits {
            Ok(hits) => {
                search.hits = hits;
                search.unavailable = None;
            }
            Err(why) => {
                search.hits.clear();
                search.unavailable = Some(why);
            }
        }
        search.cursor = search.cursor.min(search.hits.len().saturating_sub(1));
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
                    images: Vec::new(),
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
                    images: Vec::new(),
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
            News::Output(..) | News::Repaint(..) | News::Resized { .. } => {}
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

    /// Where the images of `term`'s screen go.
    pub fn screen_images(&mut self, term: TermId, images: Vec<crate::outer::ImageCells>) {
        if let Some(shell) = self.shell.as_mut().filter(|s| s.term == term) {
            shell.images = images;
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

impl Search {
    /// A new search for the query as it is now.
    fn ask(&mut self) -> Vec<Effect> {
        self.asked += 1;
        self.cursor = 0;
        let query = self.query.text().trim().to_owned();
        if query.is_empty() {
            self.hits.clear();
            self.unavailable = None;
            return Vec::new();
        }
        vec![Effect::Search {
            asked: self.asked,
            query,
        }]
    }
}
