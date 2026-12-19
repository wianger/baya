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
use core_schema::ids::{PromptId, SessionId, TermId, UnixMillis};
use core_schema::term::TermSize;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
    /// The start that failed which this form, its edit, takes the place
    /// of once sent.
    replaces: Option<SessionId>,
}

impl NewForm {
    /// After a key or paste that may have changed what it asks (`before`):
    /// it waits for no look, and an error said of what it asked before
    /// goes once it asks something else.
    fn edited(&mut self, before: &Self) {
        self.starting = false;
        if self.intent() != before.intent() {
            self.error = None;
        }
    }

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

/// A new session's form as it was sent, until it is known to have
/// started with its first prompt, or is let go.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Submitted {
    form: NewForm,
    request: NewSession,
    /// Not answered yet; otherwise refused or unanswered, said on the form.
    sending: bool,
}

impl Submitted {
    /// What it was: its agent, in its folder.
    fn label(&self) -> String {
        format!(
            "{} in {}",
            self.request.agent,
            self.form.folder.text().trim()
        )
    }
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
    /// The starts that failed or were not answered, one under the cursor:
    /// each sent again as it was, edited as new, or let go.
    Starts {
        cursor: usize,
    },
}

/// What an ask in flight was for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Create(SessionId),
    Listing,
    Import {
        label: String,
    },
    Rename(SessionId),
    Resume(SessionId),
    Delete(SessionId),
    /// Seeing to a deleted session's shells again.
    RetryCleanup(SessionId),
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
    /// New sessions' forms as sent, by session, until each is known to
    /// have started with its first prompt: one refused or unanswered waits
    /// among the starts that failed (prefix A).
    submitted: BTreeMap<SessionId, Submitted>,
    last_agent: Option<String>,
    /// Sessions deleted whose shells are not all seen to, by the name they
    /// had: each can be asked again.
    pub cleanups: BTreeMap<SessionId, String>,
    /// A session shown while it comes, and where the keys were then: if
    /// they are there still as it arrives, they go to its editor.
    arriving: Option<(SessionId, Focus)>,
    /// Starts held until what the desk keeps holds them, in order.
    held: Vec<Held>,
}

/// A start held until a copy of what the desk keeps holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Held {
    session: SessionId,
    /// The journal's revision first holding it, once handed over.
    rev: Option<u64>,
    /// The start that failed which it, an edit of it, replaces: back if it
    /// cannot be kept.
    replaced: Option<(SessionId, Submitted)>,
}

/// A form as the desk keeps it.
fn kept_form(form: &NewForm) -> crate::kept::Form {
    crate::kept::Form {
        session: form.session,
        agent: form.agent.clone(),
        folder: form.folder.text().to_owned(),
        worktree: form.worktree,
        prompt: form.prompt.draft(),
    }
}

/// A form as kept, to edit again: its folder looked at anew.
fn form_of(kept: &crate::kept::Form) -> NewForm {
    let mut folder = Input::default();
    folder.insert_str(&kept.folder);
    let mut prompt = Input::default();
    prompt.put_back(kept.prompt.clone());
    NewForm {
        session: kept.session,
        agent: kept.agent.clone(),
        folder,
        worktree: kept.worktree,
        prompt,
        field: Field::Prompt,
        error: None,
        look: Looked::default(),
        asked_look: 0,
        looking: false,
        starting: false,
        replaces: None,
    }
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
            Heard::ShellCleanup { session, cleanup } => self.cleanup_heard(session, &cleanup, true),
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
        // What was put aside, else a new one: a start that failed waits
        // apart, among the starts that failed.
        let form = if let Some(form) = self.lifecycle.draft.take() {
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
        // An edit of a start that failed is not put aside over the draft:
        // the start it edits still waits.
        if let Some(Sheet::New(mut form)) = self.lifecycle.sheet.take()
            && form.replaces.is_none()
        {
            form.starting = false;
            self.lifecycle.draft = Some(form);
        }
    }

    /// Text pasted into the field the keys are in, as one line.
    pub(crate) fn lifecycle_paste(&mut self, text: &str) -> Vec<Effect> {
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(Sheet::New(form)) = &mut self.lifecycle.sheet {
            let mut form = form.clone();
            let before = form.clone();
            match form.field {
                Field::Folder => form.folder.insert_str(text.trim()),
                Field::Prompt => form.prompt.insert_str(text),
                Field::Agent | Field::Place => {}
            }
            form.edited(&before);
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
            Some(
                Sheet::New(_)
                | Sheet::Delete { .. }
                | Sheet::Stop(_)
                | Sheet::Shells { .. }
                | Sheet::Starts { .. },
            )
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
            // What was typed comes back next time; an edit of a start that
            // failed is let go, the start it edits still waiting.
            if let Sheet::New(mut form) = sheet
                && form.replaces.is_none()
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
            Sheet::Starts { cursor } => self.starts_key(cursor, key),
        }
    }

    /// The starts that failed or were not answered, oldest first.
    #[must_use]
    pub fn failed_starts(&self) -> Vec<SessionId> {
        self.lifecycle
            .submitted
            .iter()
            .filter(|(_, s)| !s.sending)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Whether a start failed or was not answered.
    #[must_use]
    pub fn has_failed_starts(&self) -> bool {
        self.lifecycle.submitted.values().any(|s| !s.sending)
    }

    pub(crate) fn open_starts(&mut self) {
        self.lifecycle.sheet = Some(Sheet::Starts { cursor: 0 });
        self.open_sheet(Focus::Lifecycle);
    }

    /// The starts that failed: r sends one again as it was, e opens it to
    /// edit as new, f lets it go.
    fn starts_key(&mut self, cursor: usize, key: KeyEvent) -> Vec<Effect> {
        let starts = self.failed_starts();
        let cursor = cursor.min(starts.len().saturating_sub(1));
        let Some(&session) = starts.get(cursor) else {
            self.close_lifecycle();
            return Vec::new();
        };
        // Only the start the last frame showed under the cursor: one that
        // settled since, or a cursor moved and not shown yet, takes none.
        let shown = self
            .painted
            .as_ref()
            .is_none_or(|p| p.start == Some(session));
        let mut keep = |cursor| {
            self.lifecycle.sheet = Some(Sheet::Starts { cursor });
            Vec::new()
        };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => keep(cursor.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => keep((cursor + 1).min(starts.len() - 1)),
            KeyCode::Enter | KeyCode::Char('r' | 'e' | 'f') | KeyCode::Delete if !shown => {
                keep(cursor)
            }
            KeyCode::Enter | KeyCode::Char('r') => {
                self.close_lifecycle();
                self.retry_start(session)
            }
            KeyCode::Char('e') => {
                self.edit_start(session);
                Vec::new()
            }
            KeyCode::Char('f') | KeyCode::Delete => {
                self.lifecycle.submitted.remove(&session);
                self.lifecycle.coming.remove(&session);
                if starts.len() == 1 {
                    self.close_lifecycle();
                    Vec::new()
                } else {
                    keep(cursor.min(starts.len() - 2))
                }
            }
            _ => keep(cursor),
        }
    }

    /// Asks again for the start `session` as it was: the same session and
    /// first prompt, which collied makes and the worker takes once.
    fn retry_start(&mut self, session: SessionId) -> Vec<Effect> {
        if let Some(why) = self.cannot_start() {
            self.trouble(format!("cannot start it now: {why}"));
            return Vec::new();
        }
        let Some(sent) = self.lifecycle.submitted.get_mut(&session) else {
            return Vec::new();
        };
        sent.sending = true;
        sent.form.error = None;
        // As it was, its shell's size too: a session made already has its
        // shell asked for with that size.
        let request = sent.request.clone();
        let label = sent.label();
        if !self.sessions.contains_key(&session) {
            self.lifecycle.coming.insert(
                session,
                Coming {
                    importing: false,
                    label,
                    failed: None,
                },
            );
            if !self.panes.is_visible(Leaf::Conversation(session)) {
                self.show_coming(session);
            }
        }
        // Its shell is waited for beside where it shows now.
        if self.panes.leaf() == Leaf::Conversation(session) {
            self.expect_companion(session);
        }
        vec![self.ask(Asked::Create(session), Request::Create(request))]
    }

    /// Opens the start `session` as a new form, to change and send under
    /// IDs of its own; what is put aside stays as it was.
    fn edit_start(&mut self, session: SessionId) {
        let Some(sent) = self.lifecycle.submitted.get(&session) else {
            return;
        };
        let form = NewForm {
            session: new_session(self.now),
            replaces: Some(session),
            error: None,
            starting: false,
            ..sent.form.clone()
        };
        self.lifecycle.sheet = Some(Sheet::New(form));
        self.open_sheet(Focus::Lifecycle);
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
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match (key.code, form.field) {
            // A new line of the first prompt, as in the conversation's
            // editor.
            (KeyCode::Enter, Field::Prompt) if shift => form.prompt.insert('\n'),
            (KeyCode::Char('j'), Field::Prompt) if ctrl => form.prompt.insert('\n'),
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
        form.edited(&before);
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
        // The place asked for stays: a worktree outside a repository is
        // refused, never turned into work in the folder itself.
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
        // Asked anew: the old form is answered by this one, unless what
        // the desk keeps cannot hold it; then it comes back.
        let replaced = form.replaces.take().and_then(|old| {
            self.lifecycle.coming.remove(&old);
            self.lifecycle.submitted.remove(&old).map(|s| (old, s))
        });
        let place = match (&form.look.repo, form.worktree) {
            (Some(repo), true) => Place::Worktree {
                repo: repo.clone(),
                base: None,
            },
            _ => Place::Directory {
                path: folder.clone(),
            },
        };
        let request = NewSession {
            session,
            agent: form.agent.clone(),
            place,
            mode: None,
            prompt: form.prompt.draft().parts(),
            // Its session's own: the same however often it is asked, so the
            // worker takes it once.
            prompt_id: PromptId(session.0),
            shell: None,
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
        // Its shell, sized for beside where it shows now, and as asked
        // whenever it is asked again.
        let request = NewSession {
            shell: self.expect_companion(session),
            ..request
        };
        self.lifecycle.submitted.insert(
            session,
            Submitted {
                form,
                request,
                sending: true,
            },
        );
        // Asked once a copy of what the desk keeps holds it.
        self.lifecycle.held.push(Held {
            session,
            rev: None,
            replaced,
        });
        Vec::new()
    }

    /// The journal was handed revision `rev` (`written` the latest written):
    /// the starts held for a copy are in it; those a written copy holds
    /// are asked.
    pub(crate) fn starts_covered(&mut self, rev: u64, written: u64) -> Vec<Effect> {
        for held in &mut self.lifecycle.held {
            held.rev.get_or_insert(rev);
        }
        self.ask_held(written)
    }

    /// What came of the journal's copy `rev`: written, the starts it holds
    /// are asked; not, those it held are not, each waits among the starts
    /// that failed, saying why, and a start its edit replaced is back.
    pub(crate) fn starts_written(
        &mut self,
        rev: u64,
        written: &crate::journal::Written,
    ) -> Vec<Effect> {
        let Err(why) = written else {
            return self.ask_held(rev);
        };
        let (unkept, held): (Vec<Held>, Vec<Held>) = std::mem::take(&mut self.lifecycle.held)
            .into_iter()
            .partition(|h| h.rev.is_some_and(|r| r <= rev));
        self.lifecycle.held = held;
        for held in unkept {
            let text = format!("not asked: the desk could not keep a copy of it ({why})");
            if let Some(sent) = self.lifecycle.submitted.get_mut(&held.session) {
                sent.sending = false;
                sent.form.error = Some(text.clone());
            }
            self.start_failed(held.session, format!("Could not start it: {text}."));
            if let Some((old, start)) = held.replaced {
                self.lifecycle.submitted.insert(old, start);
            }
        }
        Vec::new()
    }

    /// Asks the starts a copy up to `rev` holds.
    fn ask_held(&mut self, rev: u64) -> Vec<Effect> {
        let (due, held): (Vec<Held>, Vec<Held>) = std::mem::take(&mut self.lifecycle.held)
            .into_iter()
            .partition(|h| h.rev.is_some_and(|r| r <= rev));
        self.lifecycle.held = held;
        due.into_iter()
            .filter_map(|h| {
                let request = self.lifecycle.submitted.get(&h.session)?.request.clone();
                Some(self.ask(Asked::Create(h.session), Request::Create(request)))
            })
            .collect()
    }

    /// What of the lifecycle the desk keeps: the new session's form open
    /// or put aside (an edit of a start that failed is not, as it is not
    /// put aside), and every start not known to have started.
    pub(crate) fn kept_lifecycle(&self) -> (Option<crate::kept::Form>, Vec<crate::kept::Start>) {
        let open = match &self.lifecycle.sheet {
            Some(Sheet::New(form)) if form.replaces.is_none() => Some(form),
            _ => None,
        };
        let draft = open.or(self.lifecycle.draft.as_ref()).map(kept_form);
        let starts = self
            .lifecycle
            .submitted
            .values()
            .map(|sent| crate::kept::Start {
                form: kept_form(&sent.form),
                request: sent.request.clone(),
                error: sent.form.error.clone(),
            })
            .collect();
        (draft, starts)
    }

    /// Takes back the form and the starts the desk kept: each start as not
    /// answered, to be asked again as it was or settled by its log.
    pub(crate) fn restore_lifecycle(
        &mut self,
        draft: Option<&crate::kept::Form>,
        starts: Vec<crate::kept::Start>,
    ) {
        self.lifecycle.draft = draft.map(form_of);
        for start in starts {
            let mut form = form_of(&start.form);
            form.error = start.error;
            self.lifecycle.submitted.insert(
                start.request.session,
                Submitted {
                    form,
                    request: start.request,
                    sending: false,
                },
            );
        }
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
        self.lifecycle.arriving = Some((session, self.focus));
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
                        "Could not start it: {why}. {} A sends it again, edits it as new or \
                         lets it go.",
                        self.prefix_label()
                    );
                    self.start_failed(session, text);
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
            Asked::RetryCleanup(session) => match (reply, refused) {
                (Reply::Deleted(cleanup), None) => self.cleanup_heard(session, &cleanup, true),
                (other, why) => {
                    let name = self.cleanup_name(session);
                    let why = why.unwrap_or_else(|| format!("collied answered {other:?}"));
                    self.trouble(format!("seeing to the shells of {name} again: {why}"));
                }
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
                    "collied did not answer: {why}. {} A asks again for this same session, \
                     taken once, or edits it as new.",
                    self.prefix_label()
                );
                if let Some(sent) = self.lifecycle.submitted.get_mut(&session) {
                    sent.sending = false;
                    sent.form.error = Some(format!("collied did not answer: {why}"));
                }
                self.start_failed(session, text);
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
            Asked::RetryCleanup(session) => {
                let name = self.cleanup_name(session);
                self.trouble(format!("seeing to the shells of {name} again: {why}"));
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
        if !cleanup.settled() {
            self.lifecycle.cleanups.insert(session, name);
        }
        self.cleanup_heard(session, cleanup, false);
    }

    /// The name `session` had, deleted.
    fn cleanup_name(&self, session: SessionId) -> String {
        self.lifecycle
            .cleanups
            .get(&session)
            .cloned()
            .unwrap_or_else(|| self.lifecycle_name(session))
    }

    /// What came of seeing to a deleted session's shells: all seen to, it
    /// is let go; not, said, and `last` (no more tries unasked) with how
    /// to ask again.
    fn cleanup_heard(
        &mut self,
        session: SessionId,
        cleanup: &core_schema::control::ShellCleanup,
        last: bool,
    ) {
        let name = self.cleanup_name(session);
        // Nothing to try again for these, but nothing known either.
        for term in &cleanup.uncertain {
            self.trouble(format!(
                "after deleting {name}, shell {} was gone after the host restarted while it was being seen to: whether it stopped is not known",
                term.0
            ));
        }
        if cleanup.settled() {
            if self.lifecycle.cleanups.remove(&session).is_some() && last {
                self.note = Some(format!("The shells of {name} are seen to now."));
            }
            return;
        }
        self.lifecycle.cleanups.insert(session, name.clone());
        let again = if last {
            format!(
                ": {} ? “See to deleted sessions' shells again” tries again",
                self.prefix_label()
            )
        } else {
            ": the host tries again for a few minutes".to_owned()
        };
        if let Some(why) = &cleanup.unseen {
            self.trouble(format!(
                "after deleting {name}, its shells could not be looked at ({why}){again}"
            ));
        }
        for (term, why) in &cleanup.failed {
            self.trouble(format!(
                "after deleting {name}, shell {}: {why}{again}",
                term.0
            ));
        }
    }

    /// Asks collied to see to every deleted session's shells not all seen
    /// to, again.
    pub(crate) fn retry_cleanups(&mut self) -> Vec<Effect> {
        let sessions: Vec<SessionId> = self.lifecycle.cleanups.keys().copied().collect();
        sessions
            .into_iter()
            .map(|session| {
                self.ask(
                    Asked::RetryCleanup(session),
                    Request::RetryShellCleanup { session },
                )
            })
            .collect()
    }

    /// A session's name as a sentence says it.
    pub(crate) fn lifecycle_name(&self, session: SessionId) -> String {
        self.sessions
            .get(&session)
            .map_or_else(|| "the session".to_owned(), |c| format!("“{}”", c.title()))
    }

    /// A start not made, or not known to be (`text`): said where it shows,
    /// or, if the session is here already, among the troubles.
    fn start_failed(&mut self, session: SessionId, text: String) {
        if let Some(coming) = self.lifecycle.coming.get_mut(&session) {
            coming.failed = Some(text);
        } else {
            self.trouble(text);
        }
    }

    /// After the feed said anything: sessions asked for that the desk has
    /// read are here, and agents stopped are stopped.
    pub(crate) fn lifecycle_settle(&mut self) {
        if let Some((session, focus)) = self.lifecycle.arriving
            && self.sessions.contains_key(&session)
        {
            self.lifecycle.arriving = None;
            if self.focus == focus && self.panes.leaf() == Leaf::Conversation(session) {
                self.focus = self.fitting(Focus::Input);
            }
        }
        let sessions = &self.sessions;
        self.lifecycle
            .coming
            .retain(|id, _| !sessions.contains_key(id));
        // A start that failed is settled by its session's log: there, with
        // its first prompt taken (or none asked), it needs its form no more.
        self.lifecycle.submitted.retain(|id, sent| {
            sent.sending
                || sessions.get(id).is_none_or(|tab| {
                    !sent.request.prompt.is_empty()
                        && tab.took(sent.request.prompt_id) != Some(true)
                })
        });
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
    pub(crate) fn sheet(
        frame: &mut Frame,
        desk: &Desk,
        area: Rect,
        painted: &mut crate::model::Painted,
    ) {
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
            Sheet::Starts { cursor } => painted.start = starts(frame, desk, *cursor, area),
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

    /// The starts that failed, each on two rows: what it was, its folder
    /// shortened from the left to fit, and why it did not start.
    fn starts(
        frame: &mut Frame,
        desk: &Desk,
        cursor: usize,
        area: Rect,
    ) -> Option<core_schema::ids::SessionId> {
        let starts = desk.failed_starts();
        let cursor = cursor.min(starts.len().saturating_sub(1));
        let width = area.width.saturating_sub(2);
        let mut lines: Vec<Line> = Vec::new();
        // The rows of the start under the cursor, to scroll it into view.
        let mut chosen = 0..0;
        for (at, sent) in starts
            .iter()
            .filter_map(|id| desk.lifecycle.submitted.get(id))
            .enumerate()
        {
            let why = sent.form.error.as_deref().unwrap_or("not answered");
            let agent = format!("{} in ", sent.request.agent);
            let room = usize::from(width)
                .saturating_sub(unicode_width::UnicodeWidthStr::width(agent.as_str()));
            let folder = crate::wrap::tail(sent.form.folder.text().trim(), room);
            let what = Line::raw(format!("{agent}{folder}"));
            let first = lines.len();
            lines.push(if at == cursor { what.reversed() } else { what });
            let said = [Span::raw(format!("  {why}")).dim()];
            lines.extend(crate::view::wrap(&said, width.max(1)));
            if at == cursor {
                chosen = first..lines.len();
            }
        }
        // As little scrolled as shows all of it, or its first rows.
        let rows = usize::from(area.height.saturating_sub(2));
        let top = chosen.end.saturating_sub(rows).min(chosen.start);
        frame.render_widget(
            Paragraph::new(lines)
                .scroll((u16::try_from(top).unwrap_or(u16::MAX), 0))
                .block(
                    Block::bordered()
                        .title(
                            " Starts that failed · r sends it again as it was · e edits it \
                             as new · f lets it go · Esc closes ",
                        )
                        .border_style(border(true)),
                ),
            area,
        );
        (rows > 0).then(|| starts.get(cursor).copied()).flatten()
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
        let (shown, x) = windowed(input, room);
        if focused && row < area.height {
            let x = u16::try_from(x).unwrap_or(0);
            frame.set_cursor_position((area.x + col + x, area.y + row));
        }
        shown
    }

    /// `input` on one row of `room` cells, scrolled to its cursor, and the
    /// cell the cursor is in.
    fn windowed(input: &Input, room: usize) -> (Line<'static>, usize) {
        let laid = input.layout(usize::MAX / 2);
        let text = laid.rows.join(" ");
        let before: usize = laid.rows[..laid.cursor.0]
            .iter()
            .map(|r| unicode_width::UnicodeWidthStr::width(r.as_str()) + 1)
            .sum::<usize>()
            + laid.cursor.1;
        let skip = before.saturating_sub(room);
        let shown = crate::wrap::window(&text, skip, room);
        (Line::raw(shown), before - skip)
    }

    /// The cells a form's labels take before their values.
    const LABEL: u16 = 14;
    /// The most rows of a first prompt the form shows at once.
    const PROMPT_ROWS: usize = 6;

    fn label(text: &'static str, focused: bool) -> Span<'static> {
        let span = Span::raw(format!("{text:<14}"));
        if focused {
            span.fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            span.dim()
        }
    }

    /// The rows of a value: the first after its label, the rest under the
    /// value column.
    fn field(lines: &mut Vec<Line<'static>>, label: Span<'static>, rows: Vec<Line<'static>>) {
        let mut rows = rows.into_iter();
        let first = rows.next().unwrap_or_default();
        lines.push(Line::from([vec![label], first.spans].concat()));
        for row in rows {
            let indent = Span::raw(" ".repeat(usize::from(LABEL)));
            lines.push(Line::from([vec![indent], row.spans].concat()));
        }
    }

    /// `spans` wrapped at word bounds to `width` cells, as lines.
    fn wrapped(spans: &[Span<'_>], width: usize) -> Vec<Line<'static>> {
        crate::wrap::words(spans, width)
            .into_iter()
            .map(Line::from)
            .collect()
    }

    /// What shows under the folder: what Tab completes to while it is
    /// typed in, or that it is no folder here.
    fn folder_hint(form: &NewForm, focused: bool) -> String {
        if !form.look.dirs.is_empty() && focused {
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
        }
    }

    /// Where the session works, as the form says it.
    fn place(form: &NewForm) -> String {
        match (&form.look.repo, form.worktree) {
            (Some(repo), true) => format!("‹ a worktree of {repo}, on a branch of its own ›"),
            (None, true) if form.looking => "‹ a worktree › (looking at the folder…)".to_owned(),
            (None, true) => {
                "‹ a worktree › not in a repository: choose the folder itself, or another"
                    .to_owned()
            }
            (_, false) => "‹ in the folder itself ›".to_owned(),
        }
    }

    /// Where a form of `body` rows, then `said` of what went wrong, starts
    /// in `rows`: scrolled, as measured, to keep row `focus` in view, what
    /// went wrong whole with it; or, if they cannot both fit, cut to a
    /// last row of its own (`true`).
    fn scrolled(body: usize, said: usize, focus: usize, rows: usize) -> (usize, bool) {
        let total = body + said;
        if total <= rows {
            (0, false)
        } else if said == 0 || rows < 2 {
            (focus.saturating_sub(rows.saturating_sub(1)), false)
        } else if focus >= total - rows {
            (total - rows, false)
        } else {
            let room = rows - 1;
            (
                focus
                    .saturating_sub(room - 1)
                    .min(body.saturating_sub(room)),
                true,
            )
        }
    }

    /// The prompt as typed, its lines kept, wrapped in a column `value`
    /// wide; at most a few rows shown, those around the cursor, which is
    /// where it is among them when `focused`.
    fn prompt_rows(
        form: &NewForm,
        value: usize,
        focused: bool,
    ) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
        let laid = form.prompt.layout(value.saturating_sub(1).max(1));
        let top = if focused {
            laid.cursor.0.saturating_sub(PROMPT_ROWS - 1)
        } else {
            0
        };
        let rows = if form.prompt.is_empty() && !focused {
            vec![Line::raw("(none: it starts idle)").dim()]
        } else {
            laid.rows
                .iter()
                .skip(top)
                .take(PROMPT_ROWS)
                .map(|r| Line::raw(r.clone()))
                .collect()
        };
        (rows, focused.then(|| (laid.cursor.1, laid.cursor.0 - top)))
    }

    fn new(frame: &mut Frame, desk: &Desk, form: &NewForm, area: Rect) {
        let block = Block::bordered()
            .title(" New session · ↑↓ fields · Enter starts it · Esc keeps it for later ")
            .border_style(border(true));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let here = |f: Field| form.field == f;
        // Each value within its column, rows measured as they are laid
        // down: the cursor goes where its row and column are.
        let value = usize::from(inner.width)
            .saturating_sub(usize::from(LABEL))
            .max(1);
        let mut lines: Vec<Line> = Vec::new();
        // Where the keys are: the cursor's cell and row, and the row kept
        // in view (the focused field's, or its cursor's).
        let mut cursor = None;
        let mut focus = 0;
        let agents = &desk.lifecycle.host.agents;
        let agent = if agents.is_empty() {
            Span::raw("none configured").fg(Color::Red)
        } else if agents.len() == 1 {
            Span::raw(form.agent.clone())
        } else {
            Span::raw(format!("‹ {} ›", form.agent))
        };
        field(
            &mut lines,
            label("Agent", here(Field::Agent)),
            wrapped(&[agent], value),
        );
        // A path, on one row, scrolled to its cursor.
        let room = usize::from(inner.width.saturating_sub(LABEL).saturating_sub(1)).max(1);
        let (folder, x) = windowed(&form.folder, room);
        if here(Field::Folder) {
            focus = lines.len();
            cursor = Some((x, focus));
        }
        field(
            &mut lines,
            label("Folder", here(Field::Folder)),
            vec![folder],
        );
        let under = folder_hint(form, here(Field::Folder));
        field(
            &mut lines,
            Span::raw(" ".repeat(usize::from(LABEL))),
            wrapped(&[Span::raw(under).dim()], value),
        );
        let place = place(form);
        if here(Field::Place) {
            focus = lines.len();
        }
        field(
            &mut lines,
            label("Works", here(Field::Place)),
            wrapped(&[Span::raw(place)], value),
        );
        let (prompt, at) = prompt_rows(form, value, here(Field::Prompt));
        if let Some((x, y)) = at {
            focus = lines.len() + y;
            cursor = Some((x, focus));
        }
        field(
            &mut lines,
            label("First prompt", here(Field::Prompt)),
            prompt,
        );
        lines.push(Line::raw(""));
        if form.starting {
            lines.push(Line::raw("Starting once the folder is read…").fg(Color::DarkGray));
        }
        let width = usize::from(inner.width).max(1);
        let error = form.error.clone().or_else(|| {
            desk.cannot_start()
                .map(|why| format!("Cannot start now: {why}"))
        });
        let said = error.as_ref().map_or_else(Vec::new, |error| {
            wrapped(&[Span::raw(error.clone()).fg(Color::Red)], width)
        });
        let rows = usize::from(inner.height);
        let (top, summary) = scrolled(lines.len(), said.len(), focus, rows);
        lines.extend(said);
        let mut shown: Vec<Line> = lines.into_iter().skip(top).take(rows).collect();
        if summary && let Some(error) = &error {
            shown.truncate(rows - 1);
            shown.push(Line::from(crate::wrap::head(error, width)).fg(Color::Red));
        }
        if let Some((x, y)) = cursor
            && let Some(y) = y
                .checked_sub(top)
                .filter(|y| *y < shown.len() - usize::from(summary))
            && let (Ok(x), Ok(y)) = (u16::try_from(x), u16::try_from(y))
        {
            frame.set_cursor_position((inner.x + LABEL + x, inner.y + y));
        }
        frame.render_widget(Paragraph::new(shown), inner);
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
        Some(Sheet::Starts { .. }) => &[
            ("↑↓", "choose"),
            ("r", "again as it was"),
            ("e", "edit as new"),
            ("f", "let go"),
            ("Esc", "close"),
        ],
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
