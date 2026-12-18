//! Sessions' lifecycle from the desk (round M, M5): starting one, bringing
//! in one an agent keeps itself, naming, resuming, stopping and deleting
//! them. collied does all but stopping (the worker's own, sent on the
//! connection the desk's prompts take, so it never overtakes them), and
//! the desk shows what it asked until the session's log says it happened.
//!
//! Every ask is numbered by the desk and answered once: by collied, as not
//! sent (nothing was done), or as unknown (collied went after it left). A
//! new session is named by the desk, so asking again after an unknown
//! answer never makes a second one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use core_schema::control::{Importable, NewSession, Place, Reply, Request};
use core_schema::event::user_title;
use core_schema::ids::{SessionId, TermId, UnixMillis};
use core_schema::term::TermSize;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::collied::Heard;
use crate::input::Input;
use crate::model::{Desk, Effect, Focus, Worker};
use crate::panes::Leaf;

/// collied, as the desk knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Host {
    pub link: Link,
    pub agents: Vec<String>,
    pub repos: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Link {
    /// Not reached yet.
    #[default]
    Connecting,
    /// Connected; `ready` once collied answers for every session.
    Up { ready: bool },
    /// Not connected, and why.
    Down(String),
}

/// What a folder typed in the new session's form holds, as the desk read
/// it: the directories under it that start with what follows its last
/// separator, and the repository it is in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Looked {
    /// Full paths, in name order.
    pub dirs: Vec<String>,
    /// The root of the repository holding the typed folder, if it is one.
    pub repo: Option<String>,
    /// The typed folder is a directory.
    pub exists: bool,
}

/// A session asked for that the desk has not read yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coming {
    pub importing: bool,
    /// What it is: `echo in ~/code`, or an imported session's title.
    pub label: String,
    /// Why it did not come, or that it may have.
    pub failed: Option<String>,
}

/// The new session's form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewForm {
    /// Named by the desk for what the form asks: the same while unedited,
    /// so asking again is safe; a new one once it asks something else.
    pub session: SessionId,
    pub agent: String,
    pub folder: Input,
    pub worktree: bool,
    pub prompt: Input,
    pub field: Field,
    /// What went wrong the last time it was asked.
    pub error: Option<String>,
    /// The last look at the folder, as asked by `looked`; none while a
    /// look at what is typed now is awaited.
    pub look: Looked,
    asked_look: u64,
    /// The look at what is typed now is awaited.
    pub looking: bool,
    /// Enter was pressed while the look was awaited: the form is sent once
    /// it comes, unless a key comes first.
    pub starting: bool,
    /// What was sent for this form, unedited since: sent again as it was.
    frozen: Option<Box<NewSession>>,
    /// The submission this form, edited, takes the place of.
    replaces: Option<SessionId>,
}

impl NewForm {
    /// What it asks for: an edit is a change of this.
    fn intent(&self) -> (&str, &str, bool, &str) {
        (
            &self.agent,
            self.folder.text(),
            self.worktree,
            self.prompt.text(),
        )
    }
}

/// A new session's form as it was sent, until the session starts.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Submitted {
    form: NewForm,
    request: NewSession,
    /// Not answered yet; otherwise refused or unanswered, said on the form.
    sending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Agent,
    Folder,
    Place,
    Prompt,
}

const FIELDS: [Field; 4] = [Field::Agent, Field::Folder, Field::Place, Field::Prompt];

/// The import sheet: an agent's own sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportSheet {
    pub agent: String,
    /// The folder at hand, listed first; `all` lists every folder.
    pub folder: String,
    pub all: bool,
    pub query: Input,
    pub listed: Listing,
    pub cursor: usize,
    asked: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listing {
    Asking,
    Listed {
        sessions: Vec<Importable>,
        complete: bool,
    },
    Failed(String),
}

impl ImportSheet {
    /// The listed sessions with every word typed, newest first.
    #[must_use]
    pub fn matching(&self) -> Vec<&Importable> {
        let Listing::Listed { sessions, .. } = &self.listed else {
            return Vec::new();
        };
        let query = self.query.text().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        let mut found: Vec<&Importable> = sessions
            .iter()
            .filter(|s| {
                let text = format!(
                    "{} {}",
                    s.session.title.as_deref().unwrap_or_default(),
                    s.session.cwd
                )
                .to_lowercase();
                words.iter().all(|w| text.contains(w))
            })
            .collect();
        found.sort_by_key(|s| std::cmp::Reverse(s.session.updated));
        found
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sheet {
    New(NewForm),
    Import(ImportSheet),
    Rename {
        session: SessionId,
        title: Input,
        error: Option<String>,
    },
    /// Asks before deleting, and what of its live shells, by number and
    /// tag.
    Delete {
        session: SessionId,
        shells: Vec<(TermId, String)>,
    },
    /// Which of a session's shells to show.
    Shells {
        session: SessionId,
        terms: Vec<TermId>,
        cursor: usize,
    },
    /// Asks before stopping an agent at work.
    Stop(SessionId),
}

/// What an ask in flight was for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Create(SessionId),
    Listing,
    Import { label: String },
    Rename(SessionId),
    Resume(SessionId),
    Delete(SessionId),
    OpenShell(SessionId),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lifecycle {
    pub host: Host,
    pub sheet: Option<Sheet>,
    asks: BTreeMap<u64, Asked>,
    /// Sessions asked for and not yet read, by ID.
    pub coming: BTreeMap<SessionId, Coming>,
    pub resuming: BTreeSet<SessionId>,
    pub stopping: BTreeSet<SessionId>,
    /// A new session's form put aside unsent: it comes back next time.
    draft: Option<NewForm>,
    /// New sessions' forms as sent, by session, until each starts: one
    /// refused or unanswered comes back, frozen, to be sent again.
    submitted: BTreeMap<SessionId, Submitted>,
    last_agent: Option<String>,
}

/// A session ID of this desk's clock, as a client names a session it
/// creates.
fn new_session(now: UnixMillis) -> SessionId {
    let mut random = [0; 10];
    // No randomness: the clock alone, which a second desk could repeat
    // only in the same millisecond.
    let _ = getrandom::fill(&mut random);
    SessionId::from_v7(now.0, random)
}

/// What a typed folder holds, read on the desk's computer: off its
/// thread, as a folder may be on a slow disk.
#[must_use]
pub fn look(typed: &str) -> Looked {
    let path = Path::new(typed);
    let ends_open = typed.ends_with(std::path::MAIN_SEPARATOR) || typed.ends_with('/');
    let (dir, start) = if ends_open || path.is_dir() && typed.is_empty() {
        (path.to_path_buf(), String::new())
    } else {
        (
            path.parent().map_or_else(PathBuf::new, Path::to_path_buf),
            path.file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        )
    };
    // Named as the system names it, whatever separators were typed.
    let dir: PathBuf = dir.components().collect();
    let mut dirs: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            // Hidden ones only when asked for by their dot.
            (name.starts_with(&start) && (start.starts_with('.') || !name.starts_with('.')))
                .then(|| dir.join(name).to_string_lossy().into_owned())
        })
        .collect();
    dirs.sort();
    let exists = path.is_dir();
    // Named without a separator at the end.
    let clean: PathBuf = path.components().collect();
    let repo = exists
        .then(|| {
            clean
                .ancestors()
                .find(|a| a.join(".git").exists() || a.join(".jj").is_dir())
                .map(|a| a.to_string_lossy().into_owned())
        })
        .flatten();
    Looked { dirs, repo, exists }
}

/// The longest start every one of `names` shares.
fn shared_start(names: &[String]) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    let mut end = first.len();
    for name in &names[1..] {
        end = first
            .char_indices()
            .zip(name.chars())
            .find(|((_, a), b)| a != b)
            .map_or(end.min(name.len()), |((i, _), _)| i.min(end));
    }
    first[..end].to_owned()
}

impl Desk {
    /// What the link to collied said.
    pub fn heard(&mut self, heard: Heard) -> Vec<Effect> {
        let life = &mut self.lifecycle;
        match heard {
            Heard::Up => life.host.link = Link::Up { ready: false },
            Heard::Down(why) => life.host.link = Link::Down(why),
            Heard::Agents(agents) => life.host.agents = agents,
            Heard::Repos(repos) => life.host.repos = repos,
            Heard::Ready => life.host.link = Link::Up { ready: true },
            Heard::Replied { asked, reply } => return self.replied(asked, reply),
            Heard::Companion { session, outcome } => self.companion_heard(session, outcome),
            Heard::NotSent { asked, why } => {
                self.unanswered(asked, &format!("nothing was done: {why}"));
            }
            Heard::Unknown { asked, why } => {
                self.unanswered(
                    asked,
                    &format!("{why} before answering, so it may have been done"),
                );
            }
        }
        Vec::new()
    }

    /// Why the lifecycle cannot be asked of collied now.
    #[must_use]
    pub fn host_unavailable(&self) -> Option<String> {
        match &self.lifecycle.host.link {
            Link::Connecting => Some("collied is being reached".to_owned()),
            Link::Down(why) => Some(why.clone()),
            Link::Up { ready: false } => Some("collied is still finding its workers".to_owned()),
            Link::Up { ready: true } => None,
        }
    }

    /// Why no session can be started or brought in now.
    #[must_use]
    pub fn cannot_start(&self) -> Option<String> {
        self.host_unavailable().or_else(|| {
            self.lifecycle.host.agents.is_empty().then(|| {
                format!(
                    "no agent is configured: add one to {}",
                    self.root.join("collie.toml").display()
                )
            })
        })
    }

    /// The folder the desk would start a session in: the focused
    /// session's, else where the desk was started.
    #[must_use]
    pub fn folder_at_hand(&self) -> String {
        self.conversation()
            .map_or_else(|| self.here.clone(), |c| c.origin.workspace.path.clone())
    }

    fn ask(&mut self, asked: Asked, request: Request) -> Effect {
        self.asked += 1;
        self.lifecycle.asks.insert(self.asked, asked);
        Effect::Ask {
            asked: self.asked,
            request,
        }
    }

    // ------------------------------------------------------------ sheets

    pub(crate) fn open_new(&mut self) -> Vec<Effect> {
        // The last one refused or unanswered first, frozen (unless what was
        // put aside is an edit of one), then what was put aside; never one
        // still being sent.
        let failed = self
            .lifecycle
            .submitted
            .values()
            .rev()
            .find(|s| !s.sending)
            .map(|s| NewForm {
                frozen: Some(Box::new(s.request.clone())),
                ..s.form.clone()
            });
        let edit = self
            .lifecycle
            .draft
            .as_ref()
            .is_some_and(|d| d.replaces.is_some());
        let chosen = match failed {
            Some(failed) if !edit => Some(failed),
            _ => self.lifecycle.draft.take(),
        };
        let form = if let Some(form) = chosen {
            form
        } else {
            let agents = &self.lifecycle.host.agents;
            let agent = self
                .lifecycle
                .last_agent
                .clone()
                .filter(|a| agents.contains(a))
                .or_else(|| agents.first().cloned())
                .unwrap_or_default();
            let mut folder = Input::default();
            folder.insert_str(&self.folder_at_hand());
            NewForm {
                session: new_session(self.now),
                agent,
                folder,
                worktree: false,
                prompt: Input::default(),
                field: Field::Prompt,
                error: None,
                look: Looked::default(),
                asked_look: 0,
                looking: false,
                starting: false,
                frozen: None,
                replaces: None,
            }
        };
        self.lifecycle.sheet = Some(Sheet::New(form));
        self.open_sheet(Focus::Lifecycle);
        self.look_again()
    }

    pub(crate) fn open_import(&mut self) -> Vec<Effect> {
        let Some(agent) = self.lifecycle.host.agents.first().cloned() else {
            return Vec::new();
        };
        let agent = self
            .lifecycle
            .last_agent
            .clone()
            .filter(|a| self.lifecycle.host.agents.contains(a))
            .unwrap_or(agent);
        self.lifecycle.sheet = Some(Sheet::Import(ImportSheet {
            agent,
            folder: self.folder_at_hand(),
            all: false,
            query: Input::default(),
            listed: Listing::Asking,
            cursor: 0,
            asked: 0,
        }));
        self.open_sheet(Focus::Lifecycle);
        self.list_importable()
    }

    pub(crate) fn open_rename(&mut self, session: SessionId) {
        let mut title = Input::default();
        if let Some(c) = self.sessions.get(&session) {
            title.insert_str(&c.title());
        }
        self.lifecycle.sheet = Some(Sheet::Rename {
            session,
            title,
            error: None,
        });
        self.open_sheet(Focus::Lifecycle);
    }

    pub(crate) fn open_delete(&mut self, session: SessionId) {
        let shells = self.companions_of(session);
        self.lifecycle.sheet = Some(Sheet::Delete { session, shells });
        self.open_sheet(Focus::Lifecycle);
    }

    /// Asks collied for `session`'s shell, sized `size` if known.
    pub(crate) fn open_shell(&mut self, session: SessionId, size: Option<TermSize>) -> Vec<Effect> {
        vec![self.ask(
            Asked::OpenShell(session),
            Request::OpenShell { session, size },
        )]
    }

    /// Offers the choice among `session`'s shells `terms`.
    pub(crate) fn choose_shell(&mut self, session: SessionId, terms: Vec<TermId>) {
        self.lifecycle.sheet = Some(Sheet::Shells {
            session,
            terms,
            cursor: 0,
        });
        self.open_sheet(Focus::Lifecycle);
    }

    /// Stops the session's agent: at once when it is idle, after asking
    /// when it is at work.
    pub(crate) fn stop(&mut self, session: SessionId) -> Vec<Effect> {
        let busy = self
            .sessions
            .get(&session)
            .is_some_and(|c| c.running().is_some() || !c.view.queued_prompts.is_empty());
        if busy {
            self.lifecycle.sheet = Some(Sheet::Stop(session));
            self.open_sheet(Focus::Lifecycle);
            return Vec::new();
        }
        self.stop_now(session)
    }

    fn stop_now(&mut self, session: SessionId) -> Vec<Effect> {
        self.lifecycle.stopping.insert(session);
        vec![Effect::Stop(session)]
    }

    pub(crate) fn resume(&mut self, session: SessionId) -> Vec<Effect> {
        self.lifecycle.resuming.insert(session);
        vec![self.ask(Asked::Resume(session), Request::Resume { session })]
    }

    /// Another sheet opens: a new session's form is kept for next time.
    pub(crate) fn lifecycle_aside(&mut self) {
        if let Some(Sheet::New(mut form)) = self.lifecycle.sheet.take()
            && form.frozen.is_none()
        {
            form.starting = false;
            self.lifecycle.draft = Some(form);
        }
    }

    /// `form` after a key or paste that may have changed what it asks
    /// (`before`): a changed form waits for no look, and asks anew under
    /// a session of its own.
    fn edited(&self, form: &mut NewForm, before: &NewForm) {
        form.starting = false;
        if form.intent() == before.intent() {
            return;
        }
        form.error = None;
        if form.frozen.take().is_some() {
            form.replaces = Some(form.session);
            form.session = new_session(self.now);
        }
    }

    /// Text pasted into the field the keys are in, as one line.
    pub(crate) fn lifecycle_paste(&mut self, text: &str) -> Vec<Effect> {
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(Sheet::New(mut form)) = self.lifecycle.sheet.take() {
            let before = form.clone();
            match form.field {
                Field::Folder => form.folder.insert_str(text.trim()),
                Field::Prompt => form.prompt.insert_str(text),
                Field::Agent | Field::Place => {}
            }
            self.edited(&mut form, &before);
            let look = form.folder.text() != before.folder.text();
            self.lifecycle.sheet = Some(Sheet::New(form));
            return if look { self.look_again() } else { Vec::new() };
        }
        match &mut self.lifecycle.sheet {
            Some(Sheet::Import(import)) => {
                import.query.insert_str(&line);
                import.cursor = 0;
            }
            Some(Sheet::Rename { title, .. }) => title.insert_str(&line),
            Some(Sheet::New(_) | Sheet::Delete { .. } | Sheet::Stop(_) | Sheet::Shells { .. })
            | None => {}
        }
        Vec::new()
    }

    fn close_lifecycle(&mut self) {
        self.lifecycle.sheet = None;
        self.close_sheet();
    }

    pub(crate) fn lifecycle_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(sheet) = self.lifecycle.sheet.take() else {
            self.close_sheet();
            return Vec::new();
        };
        if key.code == KeyCode::Esc {
            // What was typed comes back next time; a form sent and not
            // changed since is kept as sent already.
            if let Sheet::New(mut form) = sheet
                && form.frozen.is_none()
            {
                form.starting = false;
                self.lifecycle.draft = Some(form);
            }
            self.close_sheet();
            return Vec::new();
        }
        match sheet {
            Sheet::New(form) => self.new_key(form, key),
            Sheet::Import(import) => self.import_key(import, key),
            Sheet::Rename {
                session,
                mut title,
                error,
            } => {
                if key.code != KeyCode::Enter {
                    title.key(key);
                    self.lifecycle.sheet = Some(Sheet::Rename {
                        session,
                        title,
                        error,
                    });
                    return Vec::new();
                }
                match user_title(title.text()) {
                    Ok(kept) => {
                        self.close_lifecycle();
                        vec![self.ask(
                            Asked::Rename(session),
                            Request::Rename {
                                session,
                                title: kept,
                            },
                        )]
                    }
                    Err(why) => {
                        self.lifecycle.sheet = Some(Sheet::Rename {
                            session,
                            title,
                            error: Some(why),
                        });
                        Vec::new()
                    }
                }
            }
            // Only y (or s) does it: Enter, typed on, never deletes or
            // stops.
            Sheet::Delete { session, shells } => self.delete_key(session, shells, key),
            Sheet::Stop(session) => match key.code {
                KeyCode::Char('y' | 'Y') => {
                    self.close_lifecycle();
                    self.stop_now(session)
                }
                KeyCode::Char('n' | 'N') => {
                    self.close_lifecycle();
                    Vec::new()
                }
                _ => {
                    self.lifecycle.sheet = Some(sheet);
                    Vec::new()
                }
            },
            Sheet::Shells {
                session,
                terms,
                cursor,
            } => self.shells_key(session, terms, cursor, key),
        }
    }

    /// The Delete sheet: y deletes, keeping its shells; s stops those shown.
    fn delete_key(
        &mut self,
        session: SessionId,
        shells: Vec<(TermId, String)>,
        key: KeyEvent,
    ) -> Vec<Effect> {
        let stop = match key.code {
            KeyCode::Char('y' | 'Y') => false,
            KeyCode::Char('s' | 'S') if !shells.is_empty() => true,
            KeyCode::Char('n' | 'N') => {
                self.close_lifecycle();
                return Vec::new();
            }
            _ => {
                self.lifecycle.sheet = Some(Sheet::Delete { session, shells });
                return Vec::new();
            }
        };
        self.close_lifecycle();
        // The shells shown, by their starts: one started since is
        // kept, never stopped unseen.
        let stop_shells = if stop {
            shells.into_iter().map(|(_, tag)| tag).collect()
        } else {
            Vec::new()
        };
        vec![self.ask(
            Asked::Delete(session),
            Request::Delete {
                session,
                stop_shells,
            },
        )]
    }

    /// The choice among a session's shells.
    fn shells_key(
        &mut self,
        session: SessionId,
        terms: Vec<TermId>,
        mut cursor: usize,
        key: KeyEvent,
    ) -> Vec<Effect> {
        match key.code {
            KeyCode::Enter => {
                self.close_lifecycle();
                if let Some(term) = terms.get(cursor) {
                    self.reveal(*term);
                }
                return Vec::new();
            }
            KeyCode::Up => cursor = cursor.saturating_sub(1),
            KeyCode::Down => cursor = (cursor + 1).min(terms.len().saturating_sub(1)),
            _ => {}
        }
        self.lifecycle.sheet = Some(Sheet::Shells {
            session,
            terms,
            cursor,
        });
        Vec::new()
    }

    fn new_key(&mut self, mut form: NewForm, key: KeyEvent) -> Vec<Effect> {
        let at = FIELDS.iter().position(|f| *f == form.field).unwrap_or(0);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let before = form.clone();
        let mut look = false;
        match (key.code, form.field) {
            // Not before the folder as typed now was read.
            (KeyCode::Enter, _) if form.looking => {
                form.starting = true;
                self.lifecycle.sheet = Some(Sheet::New(form));
                return Vec::new();
            }
            (KeyCode::Enter, _) => return self.create(form),
            // Up moves inside the prompt until its first line.
            (KeyCode::Up, Field::Prompt) if !form.prompt.on_first_line() => form.prompt.key(key),
            (KeyCode::BackTab | KeyCode::Up, _) => {
                form.field = FIELDS[(at + FIELDS.len() - 1) % FIELDS.len()];
            }
            (KeyCode::Down, Field::Prompt) => form.prompt.key(key),
            (KeyCode::Down, _) | (KeyCode::Tab, Field::Agent | Field::Place | Field::Prompt) => {
                if !shift {
                    form.field = FIELDS[(at + 1) % FIELDS.len()];
                }
            }
            (KeyCode::Left | KeyCode::Right, Field::Agent) => {
                let agents = &self.lifecycle.host.agents;
                if let Some(i) = agents.iter().position(|a| *a == form.agent) {
                    let n = agents.len();
                    let next = if key.code == KeyCode::Left {
                        i + n - 1
                    } else {
                        i + 1
                    } % n;
                    form.agent.clone_from(&agents[next % n]);
                } else if let Some(first) = agents.first() {
                    form.agent.clone_from(first);
                }
            }
            (KeyCode::Left | KeyCode::Right | KeyCode::Char(' '), Field::Place) => {
                form.worktree = !form.worktree;
            }
            (KeyCode::Tab, Field::Folder) => {
                let shared = shared_start(&form.look.dirs);
                let mut done = shared.clone();
                if form.look.dirs.len() == 1 {
                    done.push(std::path::MAIN_SEPARATOR);
                }
                if !shared.is_empty() && done != form.folder.text() {
                    form.folder.clear();
                    form.folder.insert_str(&done);
                    look = true;
                }
            }
            (_, Field::Folder) => {
                let before = form.folder.text().to_owned();
                form.folder.key(key);
                look = form.folder.text() != before;
            }
            (_, Field::Prompt) => form.prompt.key(key),
            _ => {}
        }
        self.edited(&mut form, &before);
        self.lifecycle.sheet = Some(Sheet::New(form));
        if look { self.look_again() } else { Vec::new() }
    }

    /// Looks at the folder typed, numbered so a late look is not taken.
    fn look_again(&mut self) -> Vec<Effect> {
        self.asked += 1;
        let asked = self.asked;
        match &mut self.lifecycle.sheet {
            Some(Sheet::New(form)) => {
                // What was read of the folder before is of no use now.
                form.asked_look = asked;
                form.look = Looked::default();
                form.looking = true;
                vec![Effect::Look {
                    asked,
                    typed: form.folder.text().to_owned(),
                }]
            }
            _ => Vec::new(),
        }
    }

    /// What the desk read of a folder typed: a form waiting for it is
    /// sent, checked against what it asks now.
    pub fn looked(&mut self, asked: u64, looked: Looked) -> Vec<Effect> {
        let Some(Sheet::New(form)) = &mut self.lifecycle.sheet else {
            return Vec::new();
        };
        if form.asked_look != asked {
            return Vec::new();
        }
        form.looking = false;
        let starting = std::mem::take(&mut form.starting);
        // Only offered: a form waiting to start is refused, not changed.
        if looked.repo.is_none() && !starting {
            form.worktree = false;
        }
        form.look = looked;
        if !starting {
            return Vec::new();
        }
        let Some(Sheet::New(form)) = self.lifecycle.sheet.take() else {
            return Vec::new();
        };
        self.create(form)
    }

    fn create(&mut self, mut form: NewForm) -> Vec<Effect> {
        // Named without a separator at the end.
        let folder: String = Path::new(form.folder.text().trim())
            .components()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned();
        let why = if form.agent.is_empty() {
            Some("no agent to start".to_owned())
        } else if !Path::new(&folder).is_absolute() {
            Some("the folder must be a full path".to_owned())
        } else if !form.look.exists && form.look.dirs.is_empty() && form.asked_look != 0 {
            Some(format!("{folder} is not a folder on this computer"))
        } else if form.worktree && form.look.repo.is_none() {
            Some("a worktree needs a folder in a repository".to_owned())
        } else {
            self.cannot_start()
        };
        if let Some(why) = why {
            form.error = Some(why);
            self.lifecycle.sheet = Some(Sheet::New(form));
            return Vec::new();
        }
        let session = form.session;
        let label = format!("{} in {folder}", form.agent);
        self.lifecycle.last_agent = Some(form.agent.clone());
        if let Some(old) = form.replaces.take() {
            // Asked anew: the old form is answered by this one.
            self.lifecycle.submitted.remove(&old);
            self.lifecycle.coming.remove(&old);
        }
        let frozen = form.frozen.take();
        let request = if let Some(sent) = frozen {
            *sent
        } else {
            let place = match (&form.look.repo, form.worktree) {
                (Some(repo), true) => Place::Worktree {
                    repo: repo.clone(),
                    base: None,
                },
                _ => Place::Directory {
                    path: folder.clone(),
                },
            };
            NewSession {
                session,
                agent: form.agent.clone(),
                place,
                mode: None,
                prompt: form.prompt.draft().parts(),
                shell: None,
            }
        };
        form.error = None;
        self.lifecycle.coming.insert(
            session,
            Coming {
                importing: false,
                label,
                failed: None,
            },
        );
        self.close_lifecycle();
        self.show_coming(session);
        // Its shell, sized for beside where it shows now: the one thing
        // sent again that is not as it was.
        let request = NewSession {
            shell: self.expect_companion(session),
            ..request
        };
        self.lifecycle.submitted.insert(
            session,
            Submitted {
                form,
                request: request.clone(),
                sending: true,
            },
        );
        vec![self.ask(Asked::Create(session), Request::Create(request))]
    }

    /// Shows a session asked for in the focused pane, in a new tab if a
    /// terminal or another session is there.
    fn show_coming(&mut self, session: SessionId) {
        if !matches!(self.panes.leaf(), Leaf::Empty) {
            self.panes.new_tab();
        }
        self.panes.show(Leaf::Conversation(session));
        self.chosen = true;
        self.keys_to_pane();
    }

    fn list_importable(&mut self) -> Vec<Effect> {
        self.asked += 1;
        let asked = self.asked;
        let Some(Sheet::Import(import)) = &mut self.lifecycle.sheet else {
            return Vec::new();
        };
        import.asked = asked;
        import.listed = Listing::Asking;
        import.cursor = 0;
        let request = Request::Importable {
            agent: import.agent.clone(),
            only: (!import.all).then(|| import.folder.clone()),
        };
        self.lifecycle.asks.insert(asked, Asked::Listing);
        vec![Effect::Ask { asked, request }]
    }

    fn import_key(&mut self, mut import: ImportSheet, key: KeyEvent) -> Vec<Effect> {
        let count = import.matching().len();
        match key.code {
            KeyCode::Up => import.cursor = import.cursor.saturating_sub(1),
            KeyCode::Down => import.cursor = (import.cursor + 1).min(count.saturating_sub(1)),
            KeyCode::Tab => {
                import.all = !import.all;
                self.lifecycle.sheet = Some(Sheet::Import(import));
                return self.list_importable();
            }
            KeyCode::Left | KeyCode::Right if import.query.is_empty() => {
                let agents = &self.lifecycle.host.agents;
                let n = agents.len().max(1);
                let i = agents.iter().position(|a| *a == import.agent).unwrap_or(0);
                let next = if key.code == KeyCode::Left {
                    i + n - 1
                } else {
                    i + 1
                } % n;
                if let Some(agent) = agents.get(next) {
                    import.agent.clone_from(agent);
                    self.lifecycle.last_agent = Some(agent.clone());
                    self.lifecycle.sheet = Some(Sheet::Import(import));
                    return self.list_importable();
                }
            }
            KeyCode::Enter => {
                let Some(chosen) = import.matching().get(import.cursor).map(|s| (*s).clone())
                else {
                    self.lifecycle.sheet = Some(Sheet::Import(import));
                    return Vec::new();
                };
                self.close_lifecycle();
                if let Some(session) = chosen.imported {
                    self.show_coming(session);
                    return Vec::new();
                }
                if let Some(why) = self.cannot_start() {
                    self.trouble(format!("cannot import now: {why}"));
                    return Vec::new();
                }
                let label = chosen.session.title.clone().unwrap_or_else(|| {
                    format!("{}'s session in {}", import.agent, chosen.session.cwd)
                });
                let only = (!import.all).then(|| import.folder.clone());
                return vec![self.ask(
                    Asked::Import { label },
                    Request::Import {
                        agent: import.agent,
                        agent_session: chosen.session.id,
                        only,
                    },
                )];
            }
            _ => {
                import.query.key(key);
                import.cursor = 0;
            }
        }
        self.lifecycle.sheet = Some(Sheet::Import(import));
        Vec::new()
    }

    // ------------------------------------------------------------ answers

    fn replied(&mut self, asked: u64, reply: Reply) -> Vec<Effect> {
        let Some(what) = self.lifecycle.asks.remove(&asked) else {
            return Vec::new();
        };
        let refused = match &reply {
            Reply::Refused(r) => Some(r.detail.clone()),
            _ => None,
        };
        match what {
            Asked::Listing => {
                if let Some(Sheet::Import(import)) = &mut self.lifecycle.sheet
                    && import.asked == asked
                {
                    import.listed = match reply {
                        Reply::Importable { sessions, complete } => {
                            Listing::Listed { sessions, complete }
                        }
                        Reply::Refused(r) => Listing::Failed(r.detail),
                        other => Listing::Failed(format!("collied answered {other:?}")),
                    };
                }
            }
            Asked::Create(session) => match (reply, refused) {
                (Reply::Created { .. }, _) => {
                    self.lifecycle.submitted.remove(&session);
                }
                (_, why) => {
                    let why = why.unwrap_or_else(|| "collied answered oddly".to_owned());
                    if let Some(sent) = self.lifecycle.submitted.get_mut(&session) {
                        sent.sending = false;
                        sent.form.error = Some(why.clone());
                    }
                    let text = format!(
                        "Could not start it: {why}. {} a opens the form again.",
                        self.prefix_label()
                    );
                    if let Some(coming) = self.lifecycle.coming.get_mut(&session) {
                        coming.failed = Some(text);
                    }
                }
            },
            Asked::Import { label } => match reply {
                Reply::Created { session } => {
                    if !self.sessions.contains_key(&session) {
                        self.lifecycle.coming.insert(
                            session,
                            Coming {
                                importing: true,
                                label,
                                failed: None,
                            },
                        );
                    }
                    self.show_coming(session);
                }
                _ => self.trouble(format!(
                    "could not import {label}: {}",
                    refused.unwrap_or_default()
                )),
            },
            Asked::Rename(session) => match refused {
                None => self.note = Some(format!("Renamed {}.", self.lifecycle_name(session))),
                Some(why) => self.trouble(format!(
                    "could not rename {}: {why}",
                    self.lifecycle_name(session)
                )),
            },
            Asked::Resume(session) => {
                self.lifecycle.resuming.remove(&session);
                if let Some(why) = refused {
                    self.trouble(format!(
                        "could not resume {}: {why}",
                        self.lifecycle_name(session)
                    ));
                }
            }
            Asked::OpenShell(session) => self.shell_answered(session, reply),
            Asked::Delete(session) => match (reply, refused) {
                (_, Some(why)) => self.trouble(format!(
                    "could not delete {}: {why}",
                    self.lifecycle_name(session)
                )),
                (Reply::Deleted(cleanup), None) => self.deleted(session, &cleanup),
                (other, None) => self.trouble(format!("deleting: collied answered {other:?}")),
            },
        }
        Vec::new()
    }

    /// An ask collied did not answer: `why` says whether it was done.
    fn unanswered(&mut self, asked: u64, why: &str) {
        let Some(what) = self.lifecycle.asks.remove(&asked) else {
            return;
        };
        match what {
            Asked::Listing => {
                if let Some(Sheet::Import(import)) = &mut self.lifecycle.sheet
                    && import.asked == asked
                {
                    import.listed = Listing::Failed(format!("collied did not answer: {why}"));
                }
            }
            Asked::Create(session) => {
                let text = format!(
                    "collied did not answer: {why}. {} a asks again, for this same session.",
                    self.prefix_label()
                );
                if let Some(sent) = self.lifecycle.submitted.get_mut(&session) {
                    sent.sending = false;
                    sent.form.error = Some(format!("collied did not answer: {why}"));
                }
                if let Some(coming) = self.lifecycle.coming.get_mut(&session) {
                    coming.failed = Some(text);
                }
            }
            Asked::Import { label } => self.trouble(format!("importing {label}: {why}")),
            Asked::Rename(session) => {
                self.trouble(format!("renaming {}: {why}", self.lifecycle_name(session)));
            }
            Asked::Resume(session) => {
                self.lifecycle.resuming.remove(&session);
                self.trouble(format!("resuming {}: {why}", self.lifecycle_name(session)));
            }
            Asked::Delete(session) => {
                self.trouble(format!("deleting {}: {why}", self.lifecycle_name(session)));
            }
            Asked::OpenShell(session) => {
                self.note = None;
                self.trouble(format!(
                    "a shell for {}: {why}",
                    self.lifecycle_name(session)
                ));
            }
        }
    }

    /// `session` is deleted: said, with what came of its shells.
    fn deleted(&mut self, session: SessionId, cleanup: &core_schema::control::ShellCleanup) {
        let name = self.lifecycle_name(session);
        let shells = |terms: &[TermId]| {
            terms
                .iter()
                .map(|t| t.0.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut note = vec![format!("Deleted {name}.")];
        if !cleanup.stopped.is_empty() {
            note.push(format!("Stopped its shell {}.", shells(&cleanup.stopped)));
        }
        if !cleanup.kept.is_empty() {
            note.push(format!(
                "Its shell {} stays, as yours.",
                shells(&cleanup.kept)
            ));
        }
        self.note = Some(note.join(" "));
        if let Some(why) = &cleanup.unseen {
            self.trouble(format!(
                "after deleting {name}, its shells could not be looked at ({why}): the host \
                 tries again for a few minutes"
            ));
        }
        for (term, why) in &cleanup.failed {
            self.trouble(format!("after deleting {name}, shell {}: {why}", term.0));
        }
    }

    /// A session's name as a sentence says it.
    pub(crate) fn lifecycle_name(&self, session: SessionId) -> String {
        self.sessions
            .get(&session)
            .map_or_else(|| "the session".to_owned(), |c| format!("“{}”", c.title()))
    }

    /// After the feed said anything: sessions asked for that the desk has
    /// read are here, and agents stopped are stopped.
    pub(crate) fn lifecycle_settle(&mut self) {
        let sessions = &self.sessions;
        self.lifecycle
            .coming
            .retain(|id, _| !sessions.contains_key(id));
        // A session that started needs its form no more, answered or not.
        self.lifecycle
            .submitted
            .retain(|id, _| !sessions.contains_key(id));
        self.lifecycle.stopping.retain(|id| {
            sessions
                .get(id)
                .is_some_and(|c| c.worker != Worker::Stopped)
        });
    }
}

// ---------------------------------------------------------------- drawing

mod draw {
    use ratatui::Frame;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier, Style, Stylize as _};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

    use super::{Field, ImportSheet, Listing, NewForm, Sheet};
    use crate::input::Input;
    use crate::model::Desk;
    use crate::view::border;

    /// The lifecycle sheet open over the panes.
    pub(crate) fn sheet(frame: &mut Frame, desk: &Desk, area: Rect) {
        let Some(sheet) = &desk.lifecycle.sheet else {
            return;
        };
        match sheet {
            Sheet::New(form) => new(frame, desk, form, area),
            Sheet::Import(import) => self::import(frame, desk, import, area),
            Sheet::Rename { title, error, .. } => {
                let block = Block::bordered()
                    .title(" Rename · Enter keeps it · empty takes the name back · Esc closes ")
                    .border_style(border(true));
                let inner = block.inner(area);
                frame.render_widget(block, area);
                let mut lines = vec![edited(frame, title, inner, 0, true)];
                if let Some(error) = error {
                    lines.push(Line::raw(error.clone()).fg(Color::Red));
                }
                frame.render_widget(Paragraph::new(lines), inner);
            }
            Sheet::Delete { session, shells } if shells.is_empty() => confirm(
                frame,
                area,
                " Delete · y deletes · Esc keeps it ",
                deleting(desk, *session, shells),
            ),
            Sheet::Delete { session, shells } => confirm(
                frame,
                area,
                " Delete · y keeps its shells · s stops them · Esc keeps it ",
                deleting(desk, *session, shells),
            ),
            Sheet::Shells {
                session,
                terms,
                cursor,
            } => {
                let lines: Vec<Line> = terms
                    .iter()
                    .enumerate()
                    .map(|(at, term)| {
                        let name = desk.terms.iter().find(|t| t.id == *term).map_or_else(
                            || format!("terminal {}", term.0),
                            crate::sidebar::term_name,
                        );
                        let line = Line::raw(format!("{name} #{}", term.0));
                        if at == *cursor { line.reversed() } else { line }
                    })
                    .collect();
                let title = format!(
                    " {}'s shells · Enter shows it · Esc closes ",
                    desk.lifecycle_name(*session)
                );
                frame.render_widget(
                    Paragraph::new(lines)
                        .block(Block::bordered().title(title).border_style(border(true))),
                    area,
                );
            }
            Sheet::Stop(session) => confirm(
                frame,
                area,
                " Stop agent · y stops it · Esc keeps it running ",
                format!(
                    "Stop {}'s agent? Its running turn ends, and what waits for the next \
                     one waits for it to resume. Its shell, if any, stays.",
                    desk.lifecycle_name(*session)
                ),
            ),
        }
    }

    fn deleting(
        desk: &Desk,
        session: core_schema::ids::SessionId,
        shells: &[(core_schema::ids::TermId, String)],
    ) -> String {
        let name = desk.lifecycle_name(session);
        let place = desk.sessions.get(&session).map(|c| &c.origin.workspace);
        let stays = match place.map(|w| w.mode) {
            Some(core_schema::collab::WorkspaceMode::Snapshot) => format!(
                " Its snapshot {} goes too.",
                place.map_or("", |w| w.path.as_str())
            ),
            Some(core_schema::collab::WorkspaceMode::Worktree) => format!(
                " Its worktree {} stays, with its branch: it is your work.",
                place.map_or("", |w| w.path.as_str())
            ),
            _ => " Its folder stays.".to_owned(),
        };
        let mut text = format!("Delete {name}? Its history goes for good.{stays}");
        if !shells.is_empty() {
            let named: Vec<String> = shells
                .iter()
                .map(|(term, _)| {
                    desk.terms.iter().find(|t| t.id == *term).map_or_else(
                        || format!("terminal {}", term.0),
                        |t| format!("{} #{} in {}", crate::sidebar::term_name(t), term.0, t.cwd),
                    )
                })
                .collect();
            text = format!(
                "{text} Its shells run: {}. Kept, they are yours, belonging to no session; \
                 stopped, what runs in them ends.",
                named.join(", ")
            );
        }
        text
    }

    fn confirm(frame: &mut Frame, area: Rect, title: &'static str, text: String) {
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: true })
                .block(Block::bordered().title(title).border_style(border(true))),
            area,
        );
    }

    /// One line of `input`, its cursor placed when `focused`, scrolled so
    /// the cursor shows; `col` is where it starts in `area`'s row `row`.
    fn edited(
        frame: &mut Frame,
        input: &Input,
        area: Rect,
        col: u16,
        focused: bool,
    ) -> Line<'static> {
        edited_at(frame, input, area, (col, 0), focused)
    }

    fn edited_at(
        frame: &mut Frame,
        input: &Input,
        area: Rect,
        (col, row): (u16, u16),
        focused: bool,
    ) -> Line<'static> {
        let room = usize::from(area.width.saturating_sub(col).saturating_sub(1)).max(1);
        let laid = input.layout(usize::MAX / 2);
        let text = laid.rows.join(" ");
        let before: usize = laid.rows[..laid.cursor.0]
            .iter()
            .map(|r| unicode_width::UnicodeWidthStr::width(r.as_str()) + 1)
            .sum::<usize>()
            + laid.cursor.1;
        let skip = before.saturating_sub(room);
        let shown = crate::wrap::window(&text, skip, room);
        if focused && row < area.height {
            let x = u16::try_from(before - skip).unwrap_or(0);
            frame.set_cursor_position((area.x + col + x, area.y + row));
        }
        Line::raw(shown)
    }

    fn label(text: &'static str, focused: bool) -> Span<'static> {
        let span = Span::raw(format!("{text:<14}"));
        if focused {
            span.fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            span.dim()
        }
    }

    fn new(frame: &mut Frame, desk: &Desk, form: &NewForm, area: Rect) {
        let block = Block::bordered()
            .title(" New session · ↑↓ fields · Enter starts it · Esc keeps it for later ")
            .border_style(border(true));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let here = |f: Field| form.field == f;
        let mut lines: Vec<Line> = Vec::new();
        let agents = &desk.lifecycle.host.agents;
        lines.push(Line::from(vec![
            label("Agent", here(Field::Agent)),
            if agents.is_empty() {
                Span::raw("none configured").fg(Color::Red)
            } else if agents.len() == 1 {
                Span::raw(form.agent.clone())
            } else {
                Span::raw(format!("‹ {} ›", form.agent))
            },
        ]));
        let folder = edited_at(frame, &form.folder, inner, (14, 1), here(Field::Folder));
        lines.push(Line::from(
            [vec![label("Folder", here(Field::Folder))], folder.spans].concat(),
        ));
        let under = if !form.look.dirs.is_empty() && here(Field::Folder) {
            let names: Vec<String> = form
                .look
                .dirs
                .iter()
                .take(6)
                .map(|d| {
                    std::path::Path::new(d)
                        .file_name()
                        .map_or_else(|| d.clone(), |n| n.to_string_lossy().into_owned())
                })
                .collect();
            let more = form.look.dirs.len().saturating_sub(6);
            let more = if more > 0 {
                format!(" +{more}")
            } else {
                String::new()
            };
            format!("Tab completes: {}{more}", names.join("  "))
        } else if form.look.exists {
            String::new()
        } else {
            "not a folder on this computer".to_owned()
        };
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(14)),
            Span::raw(under).dim(),
        ]));
        let place = match (&form.look.repo, form.worktree) {
            (Some(repo), true) => format!("‹ a worktree of {repo}, on a branch of its own ›"),
            (Some(_), false) => "‹ in the folder itself ›".to_owned(),
            (None, _) => "in the folder itself (not in a repository: no worktree)".to_owned(),
        };
        lines.push(Line::from(vec![
            label("Works", here(Field::Place)),
            Span::raw(place),
        ]));
        let prompt = edited_at(frame, &form.prompt, inner, (14, 4), here(Field::Prompt));
        let prompt = if form.prompt.is_empty() && !here(Field::Prompt) {
            Line::raw("(none: it starts idle)").dim()
        } else {
            prompt
        };
        lines.push(Line::from(
            [
                vec![label("First prompt", here(Field::Prompt))],
                prompt.spans,
            ]
            .concat(),
        ));
        lines.push(Line::raw(""));
        if form.starting {
            lines.push(Line::raw("Starting once the folder is read…").fg(Color::DarkGray));
        }
        if let Some(error) = &form.error {
            lines.push(Line::raw(error.clone()).fg(Color::Red));
        } else if let Some(why) = desk.cannot_start() {
            lines.push(Line::raw(format!("Cannot start now: {why}")).fg(Color::Red));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }

    fn import(frame: &mut Frame, desk: &Desk, import: &ImportSheet, area: Rect) {
        let scope = if import.all {
            "every folder".to_owned()
        } else {
            import.folder.clone()
        };
        let agents = if desk.lifecycle.host.agents.len() > 1 {
            format!("‹ {} › ", import.agent)
        } else {
            format!("{} ", import.agent)
        };
        let block = Block::bordered()
            .title(format!(
                " Import {agents}· {scope} · Tab: {} · Enter · Esc ",
                if import.all {
                    "this folder"
                } else {
                    "every folder"
                }
            ))
            .border_style(border(true));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.height < 3 {
            return;
        }
        let query = Rect { height: 1, ..inner };
        let list = Rect {
            y: inner.y + 1,
            height: inner.height - 1,
            ..inner
        };
        let typed = edited(frame, &import.query, query, 2, true);
        frame.render_widget(
            Paragraph::new(Line::from(
                [vec![Span::raw("› ").fg(Color::Cyan)], typed.spans].concat(),
            )),
            query,
        );
        let say = |frame: &mut Frame, text: String| {
            frame.render_widget(Paragraph::new(text).dim().wrap(Wrap { trim: true }), list);
        };
        match &import.listed {
            Listing::Asking => say(frame, format!("Asking {} for its sessions…", import.agent)),
            Listing::Failed(why) => say(frame, format!("Cannot list them: {why}")),
            Listing::Listed { sessions, complete } => {
                let found = import.matching();
                if found.is_empty() {
                    let text = if sessions.is_empty() && !import.all {
                        format!(
                            "{} keeps no session in {}. Tab lists every folder.",
                            import.agent, import.folder
                        )
                    } else if sessions.is_empty() {
                        format!("{} keeps no session.", import.agent)
                    } else {
                        "None has those words.".to_owned()
                    };
                    say(frame, text);
                    return;
                }
                let mut items: Vec<ListItem> = found
                    .iter()
                    .map(|s| {
                        let title = s
                            .session
                            .title
                            .clone()
                            .unwrap_or_else(|| "(untitled)".to_owned());
                        let when = s.session.updated.map_or_else(String::new, |at| {
                            format!(" · {}", crate::troubles::ago(desk.now, at))
                        });
                        let mut spans = vec![Span::raw(title)];
                        if import.all {
                            spans.push(Span::raw(format!(" · {}", s.session.cwd)).dim());
                        }
                        spans.push(Span::raw(when).dim());
                        if s.imported.is_some() {
                            spans.push(
                                Span::raw(" · here already: Enter opens it").fg(Color::Green),
                            );
                        }
                        ListItem::new(Line::from(spans))
                    })
                    .collect();
                if !complete {
                    items.push(ListItem::new(
                        Line::raw("Too many to list at once: one folder lists them all.").dim(),
                    ));
                }
                let mut state = ListState::default().with_selected(Some(import.cursor));
                frame.render_stateful_widget(
                    List::new(items).highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
                    list,
                    &mut state,
                );
            }
        }
    }
}

pub(crate) use draw::sheet as draw;

/// The footer's hints while a lifecycle sheet is open.
pub(crate) fn hints(desk: &Desk) -> Vec<(String, String)> {
    let pairs: &[(&str, &str)] = match &desk.lifecycle.sheet {
        Some(Sheet::New(_)) => &[
            ("↑↓", "field"),
            ("←→", "choose"),
            ("Tab", "complete"),
            ("Enter", "start"),
            ("Esc", "later"),
        ],
        Some(Sheet::Import(_)) => &[
            ("type", "find"),
            ("←→", "agent"),
            ("Tab", "folders"),
            ("Enter", "import"),
            ("Esc", "close"),
        ],
        Some(Sheet::Rename { .. }) => &[("Enter", "rename"), ("Esc", "close")],
        Some(Sheet::Shells { .. }) => &[("↑↓", "choose"), ("Enter", "show"), ("Esc", "close")],
        Some(Sheet::Delete { shells, .. }) if !shells.is_empty() => &[
            ("y", "delete, keep shells"),
            ("s", "delete, stop shells"),
            ("n/Esc", "no"),
        ],
        _ => &[("y", "yes"), ("n/Esc", "no")],
    };
    pairs
        .iter()
        .map(|(k, w)| ((*k).to_owned(), (*w).to_owned()))
        .collect()
}
