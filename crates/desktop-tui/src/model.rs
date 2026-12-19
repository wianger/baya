//! The desktop's state and what keys and the feed do to it. Pure: it
//! never touches the terminal, the disk or a worker; what should happen
//! outside comes back as [`Effect`]s.

use std::collections::{BTreeMap, BTreeSet};

use core_ports::{SearchHit, SessionOrigin, TermInfo, TermState};
use core_reducer::keys::{self, Key, Mods};
use core_reducer::{LiveOutcome, PendingApproval, Session, SessionView, TimelineItem, TurnStatus};
use core_schema::event::{Event, Titles};
use core_schema::ids::TermId;
use core_schema::ids::{PromptId, SessionId, ToolCallId, TurnId, UnixMillis};
use core_schema::live::LiveBody;
use core_schema::term::TermSnapshot;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::feed::Update;
use crate::input::{Draft, Input};
use crate::kept::{Sent, Submission, SubmitId};
use crate::layout::PaneId;
use crate::panes::{Leaf, Panes};
use crate::shells::News;
use crate::sidebar::Row;
use serde::{Deserialize, Serialize};

/// Where keys go: the sidebar, a part of the focused pane, or a sheet
/// over the panes. A pane's parts follow what it shows: a conversation's
/// timeline, decision and editor, a terminal, changes, or nothing yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Focus {
    Sidebar,
    Timeline,
    Input,
    /// The decision shown in the focused conversation.
    Decision,
    /// The focused terminal: every key but the prefix goes to it.
    Shell,
    /// The focused terminal in copy mode: keys move over its frozen view.
    Copy,
    /// The focused pane's changes.
    Changes,
    /// The focused pane, empty.
    Blank,
    /// The search box and its hits.
    Search,
    /// The command list.
    Commands,
    /// What went wrong, newest first.
    Troubles,
    /// A session's lifecycle: new, import, rename, delete, stop.
    Lifecycle,
}

impl Focus {
    /// Whether it is a sheet over the panes, which goes back where it
    /// came from when closed.
    #[must_use]
    pub fn is_sheet(self) -> bool {
        matches!(
            self,
            Self::Search | Self::Commands | Self::Troubles | Self::Lifecycle
        )
    }
}

/// The most bytes asked of the terminal's clipboard: past this, terminals
/// and multiplexers drop OSC 52 without a word.
pub const COPY_MOST: usize = 100_000;

/// The most hits a search shows.
pub const SEARCH_LIMIT: u32 = 50;

/// A search through every session's text: what this desk has read,
/// found at once, and the host's index (`index.db`), merged in when it
/// answers. The index may be missing or behind; the desk's own sessions
/// are as new as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Search {
    pub query: Input,
    /// The search last asked; answers to older ones are dropped.
    pub asked: u64,
    /// The search the index's hits answer.
    pub answered: u64,
    /// The index's hits, for `answered`.
    pub indexed: Vec<SearchHit>,
    /// What this desk's own sessions hold, for `asked`.
    pub local: Vec<SearchHit>,
    pub cursor: usize,
    /// Why the index could not answer: only the desk's own were searched.
    pub unavailable: Option<String>,
    /// Why the hit chosen did not open.
    pub note: Option<String>,
}

/// The most files a picker shows.
pub const FILES_LIMIT: usize = 30;

/// The `@` picker over the editor, while a query is typed: the session's
/// files the host finds for it. The last answer stays, narrowed by the
/// host's next, until that comes.
#[derive(Clone, Debug, PartialEq)]
pub struct Picker {
    pub session: SessionId,
    /// The ask the hits answer, and the query and ask last made: the hits
    /// are for what is typed only while they answer the last ask (each
    /// query asks anew, a query typed again too).
    pub answered: Option<u64>,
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

/// The decision the view showed at the last frame: only it is decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offered {
    pub session: SessionId,
    pub request: core_schema::ids::RequestId,
    pub fence: core_schema::ids::FenceEpoch,
    /// Whether all of it showed at once, so its numbers did: digits decide
    /// only then.
    pub whole: bool,
    /// The option painted under the cursor: Enter takes only it.
    pub option: Option<String>,
    /// What it asks was read from its first line, and so was the option
    /// under the cursor (on screen whole, or read to its last line).
    pub seen: bool,
}

/// What Enter sent, waiting for a written copy that holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Committing {
    submission: Submission,
    /// The journal's revision first holding it, once handed over.
    rev: Option<u64>,
    since: UnixMillis,
    /// Sent before, maybe arrived (Alt+R): not going, it is uncertain as
    /// it was, never plain text in the input.
    again: bool,
}

/// Where what was taken back went: `new` texts into the input, `again`
/// sent again back with what may have arrived.
fn taken_back(new: usize, again: usize) -> &'static str {
    match (new, again) {
        (_, 0) => "back in the input",
        (0, _) => "back with what may have arrived (Alt+R sends it again, Alt+X takes it back)",
        _ => {
            "new text back in the input, what was sent again back with what may have \
             arrived (Alt+R, Alt+X)"
        }
    }
}

/// How long what waits for its copy waits before it is said.
pub const COMMIT_QUIET: u64 = 300;

/// Which decision a session shows, and where in it the cursor is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choosing {
    /// The request shown, while it waits; otherwise the one waiting
    /// longest.
    pub request: Option<core_schema::ids::RequestId>,
    pub option: usize,
    /// The decision the cursor and the box belong to: another resets them.
    pub shown: Option<(core_schema::ids::RequestId, core_schema::ids::FenceEpoch)>,
    /// The box it shows in, as the last frame left it.
    pub view: DecisionBox,
    /// The cursor moved since the last frame: the box follows it.
    pub moved: bool,
}

/// What a frame painted: keys, pastes and clicks go only to what is on
/// screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Painted {
    /// Terminals whose screens were painted, by the attachment painted.
    pub terms: BTreeMap<TermId, u64>,
    /// Conversations whose editor was painted.
    pub editors: BTreeSet<SessionId>,
    /// The `@` picker's file under the cursor, answering what was typed,
    /// painted on its row: only it is picked.
    pub pick: Option<PickPainted>,
    /// What may not have arrived, as each conversation's editor showed it
    /// first, and whether all it risks showed (a steer may arrive twice):
    /// only that is sent again.
    pub uncertain: BTreeMap<SessionId, (SubmitId, bool)>,
    /// The failed start under the Starts sheet's cursor, as painted: only
    /// it is sent again, edited or let go.
    pub start: Option<SessionId>,
    /// The trouble the strip painted, if all its text showed.
    pub strip: Option<String>,
    /// Terminals whose panes were painted, whatever showed in them (copy
    /// mode too): what opens beside one is seen there.
    pub shown: BTreeSet<TermId>,
}

/// A picker's file as a frame painted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickPainted {
    pub session: SessionId,
    /// The ask its hits answered.
    pub asked: u64,
    pub root: usize,
    pub path: String,
}

/// A decision's box: it scrolls on its own, and knows how much of the
/// decision was read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecisionBox {
    /// The first line shown.
    pub top: usize,
    /// Lines read from the first without a gap.
    pub covered: usize,
    /// Lines the box shows at once.
    pub rows: usize,
    /// What it was laid out as: what it asks and the width. Another
    /// layout is read anew.
    pub laid: u64,
}

/// A terminal being watched, as a pane shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    pub term: TermId,
    /// When the terminal watched was made: only that one is.
    pub created_ms: u64,
    /// Which attachment this is: one ended is not taken for the next.
    pub attach: u64,
    /// Its screen: the attachment's once drawn, until then an earlier
    /// one's (shown, never typed into).
    pub screen: Option<TermSnapshot>,
    /// Whether `screen` is this attachment's, drawn.
    pub drawn: bool,
    /// Why it can no longer be watched, once it cannot.
    pub ended: Option<String>,
    /// Lost, the terminal running on: when it is watched again.
    pub again: Option<UnixMillis>,
    /// Times it was lost since a screen was last drawn.
    pub losses: u32,
    /// Where its screen's images go.
    pub images: Vec<crate::outer::ImageCells>,
    /// It had ended before it was shown: its text is read back (as hc
    /// keeps it, without styles) at the size it last had, never watched.
    pub read: Option<(u16, u16)>,
    /// Its pane is in the tab shown. A hidden one stays attached, its
    /// output taken in, its screen neither told nor resized until shown.
    pub shown: bool,
    /// Attached and sized, it has printed nothing: Enter in its pane
    /// uses it as it is.
    pub silent: bool,
}

/// The first wait before a terminal lost is watched again, and the
/// longest.
pub const AGAIN_FIRST_MS: u64 = 250;
pub const AGAIN_MAX_MS: u64 = 5_000;

impl Shell {
    /// The wait before watching again after `tries` losses: doubling from
    /// [`AGAIN_FIRST_MS`] to [`AGAIN_MAX_MS`], a fifth of it varied by
    /// terminal and try, so that terminals lost together come back apart.
    #[must_use]
    pub fn again_after(term: TermId, tries: u32) -> u64 {
        let wait = AGAIN_FIRST_MS
            .saturating_mul(1 << tries.min(5))
            .min(AGAIN_MAX_MS);
        let spread = (u64::from(term.0).wrapping_mul(0x9e37_79b9) ^ (u64::from(tries) * 0x85eb))
            % (wait / 5 + 1);
        wait - wait / 10 + spread
    }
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
    /// Starts a turn, or queues `draft` for the next one, under `id`: the
    /// worker takes an ID once, so sending it again is safe.
    Prompt {
        session: SessionId,
        submit: SubmitId,
        id: PromptId,
        draft: Draft,
    },
    /// Adds `draft` to the running `turn`.
    Steer {
        session: SessionId,
        submit: SubmitId,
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
    /// Asks the terminal to put `text` on the clipboard (OSC 52): it
    /// cannot say whether it did.
    Copy(String),
    /// Saves `text` in a file of the desk's own; where comes back to
    /// [`Desk::saved`].
    Save(String),
    /// Starts a shell in `cwd`, or where the desk was started (or `argv`,
    /// when it is not empty); it comes back as [`News::Started`].
    /// Terminals are watched as the desk's [`Desk::watched`] says, never
    /// by an effect.
    RunShell {
        cwd: Option<String>,
        argv: Vec<String>,
    },
    /// Reads everything `term` keeps as text in its engine for `attach`;
    /// it comes to [`Desk::term_exported`].
    TermExport {
        job: u64,
        term: TermId,
        attach: u64,
        export: crate::copying::Export,
    },
    /// Saves a terminal's text to a file; where it went comes to
    /// [`Desk::exported`].
    Export {
        job: u64,
        text: String,
    },
    /// Types into `term`.
    ShellInput {
        term: TermId,
        bytes: Vec<u8>,
    },
    /// Lets go of a key in `term`, only through `attach`, which heard it
    /// pressed: room is kept for it however much was typed.
    ShellRelease {
        term: TermId,
        attach: u64,
        bytes: Vec<u8>,
    },
    /// Draws `term`'s screen through `attach` as it is, though it printed
    /// nothing.
    UseAnyway {
        term: TermId,
        attach: u64,
    },
    /// Reads `count` history rows of `term`'s engine for `attach` from
    /// `from`, numbered in `generation`; they come to
    /// [`Desk::rows_read`].
    TermRows {
        term: TermId,
        attach: u64,
        generation: u64,
        from: core_schema::term::RowId,
        count: u16,
    },
    /// Opens a web link with the system's opener; a failure comes to
    /// [`Desk::trouble`].
    OpenLink(String),
    /// Searches a slice of `term`'s history in its engine for `attach`;
    /// what it finds comes to [`Desk::found`].
    TermFind {
        term: TermId,
        attach: u64,
        find: crate::copying::Find,
    },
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
    /// Asks collied (numbered `asked`); the answer comes to
    /// [`Desk::heard`].
    Ask {
        asked: u64,
        request: core_schema::control::Request,
    },
    /// Reads the folder typed in the new session's form; the answer comes
    /// to [`Desk::looked`].
    Look {
        asked: u64,
        typed: String,
    },
    /// Stops the session's agent and worker, through the worker, after
    /// what the desk sent it before.
    Stop(SessionId),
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
pub struct Conversation {
    pub origin: SessionOrigin,
    reduced: Session,
    /// The reduced view, brought up to date with what changed whenever
    /// the session does.
    pub view: SessionView,
    /// The revision of the reduced session `view` shows.
    rev: u64,
    pub worker: Worker,
    /// Which time the desktop follows its worker: what an older follow
    /// says late is not taken.
    follow: Option<u64>,
    /// When anything last happened in it, as far as the desktop knows.
    pub touched: UnixMillis,
    pub input: Input,
    /// Where it is read from: the item under the cursor and the first row
    /// shown, by name.
    pub reading: crate::reading::Reading,
    /// Tool calls, terminals and thoughts shown in full.
    pub unfolded: BTreeSet<Fold>,
    /// Deleted elsewhere while its editor held text: kept, read-only, so
    /// the text is neither lost nor sent to another session.
    pub gone: bool,
    /// What was sent and not yet answered, oldest first; each answer
    /// names the one it is of.
    in_flight: std::collections::VecDeque<Submission>,
    /// What Enter sent that waits for a written copy holding it, oldest
    /// first: it goes once one is, or comes back into the input if none
    /// can be.
    committing: Vec<Committing>,
    /// The decision shown, and its cursor.
    pub choosing: Choosing,
    /// What may or may not have reached the worker, oldest first: kept
    /// apart from what is typed, until the log settles it or it is sent
    /// again or taken back.
    uncertain: Vec<Submission>,
    /// Of what is in flight, what was sent again from `uncertain`: not
    /// taken, it goes back there.
    again: Vec<SubmitId>,
}

/// What can be folded.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fold {
    Tool(ToolCallId),
    /// A message's thoughts.
    Thinking(core_schema::ids::MessageId),
    Terminal(core_schema::ids::AgentTermId),
}

impl Conversation {
    fn new(origin: SessionOrigin, reduced: Session, touched: UnixMillis) -> Self {
        let changes = reduced.changes_since(0);
        let rev = changes.rev;
        let mut view = SessionView::default();
        view.apply(changes);
        Self {
            origin,
            reduced,
            view,
            rev,
            worker: Worker::Stopped,
            follow: None,
            touched,
            input: Input::default(),
            reading: crate::reading::Reading::default(),
            unfolded: BTreeSet::new(),
            gone: false,
            in_flight: std::collections::VecDeque::new(),
            committing: Vec::new(),
            choosing: Choosing::default(),
            uncertain: Vec::new(),
            again: Vec::new(),
        }
    }

    /// The items that show: those a cursor can be on.
    fn shown(&self) -> impl DoubleEndedIterator<Item = &TimelineItem> {
        self.view.timeline.iter().filter(|i| crate::text::shows(i))
    }

    /// The item under the cursor: the one named, else the newest shown.
    #[must_use]
    pub fn current(&self) -> Option<&TimelineItem> {
        match &self.reading.cursor {
            Some(key) => self
                .view
                .timeline
                .iter()
                .rev()
                .find(|i| crate::text::is(i, key))
                .or_else(|| self.shown().next_back()),
            None => self.shown().next_back(),
        }
    }

    /// The cursor `by` items on (back when negative), among those shown;
    /// past the newest, it follows.
    fn step(&mut self, by: isize) {
        let shown: Vec<core_schema::event::EventKey> =
            self.shown().map(TimelineItem::key).collect();
        let Some(last) = shown.len().checked_sub(1) else {
            return;
        };
        let at = self
            .reading
            .cursor
            .as_ref()
            .and_then(|key| shown.iter().position(|k| k == key))
            .unwrap_or(last);
        let to = at.checked_add_signed(by).unwrap_or(0);
        if to > last {
            self.reading.follow();
            return;
        }
        self.reading.cursor = Some(shown[to].clone());
        self.reading.reveal = true;
    }

    /// The top `rows` on (back when negative); following, down is as far
    /// as it goes.
    fn scroll(&mut self, rows: isize) {
        if rows > 0 && self.reading.following() {
            return;
        }
        self.reading.moved += rows;
    }

    /// How many of what was sent are not yet answered, or wait to go.
    #[must_use]
    pub fn sending(&self) -> usize {
        self.in_flight.len() + self.committing.len()
    }

    /// Since when what waits longest for its copy has waited.
    #[must_use]
    pub fn committing_since(&self) -> Option<UnixMillis> {
        self.committing.first().map(|c| c.since)
    }

    /// Takes back what waits for its copy: new text into the input, in
    /// the order typed and before what was typed since; what was sent
    /// again back to the front of `uncertain`, as it was. How many of each.
    fn take_back_committing(&mut self) -> (usize, usize) {
        let (again, new): (Vec<Committing>, Vec<Committing>) = std::mem::take(&mut self.committing)
            .into_iter()
            .partition(|c| c.again);
        let counts = (new.len(), again.len());
        for c in new.into_iter().rev() {
            self.input.put_back(c.submission.draft);
        }
        self.uncertain
            .splice(0..0, again.into_iter().map(|c| c.submission));
        counts
    }

    /// Sends what a written copy up to `rev` holds, in the order typed.
    /// A steer sent again goes only into the turn it steered, still
    /// running: else it is uncertain as it was. What there is to say of
    /// it goes in `note`.
    fn send_committed(&mut self, rev: u64, note: &mut Option<String>) -> Vec<Effect> {
        let (held, waiting): (Vec<Committing>, Vec<Committing>) =
            std::mem::take(&mut self.committing)
                .into_iter()
                .partition(|c| c.rev.is_some_and(|r| r <= rev));
        self.committing = waiting;
        let mut effects = Vec::new();
        for c in held {
            if c.again {
                if let Sent::Steer(turn) = c.submission.sent {
                    if self.running() != Some(turn) {
                        *note = Some(
                            "Not sent again: the turn it steered has ended. Alt+X brings its \
                             text back to send anew."
                                .to_owned(),
                        );
                        self.uncertain.insert(0, c.submission);
                        continue;
                    }
                    *note = Some(
                        "Sent again: if the first did arrive, the turn hears it twice.".to_owned(),
                    );
                }
                self.again.push(c.submission.id);
            }
            effects.push(self.submit(c.submission));
        }
        effects
    }

    /// What may or may not have reached the worker, oldest first.
    #[must_use]
    pub fn uncertain(&self) -> &[Submission] {
        &self.uncertain
    }

    /// Sends `submission`, waiting for its answer: what to carry out.
    fn submit(&mut self, submission: Submission) -> Effect {
        let session = self.origin.session;
        let submit = submission.id;
        let effect = match submission.sent {
            Sent::Prompt(id) => Effect::Prompt {
                session,
                submit,
                id,
                draft: submission.draft.clone(),
            },
            Sent::Steer(turn) => Effect::Steer {
                session,
                submit,
                turn,
                draft: submission.draft.clone(),
            },
        };
        self.in_flight.push_back(submission);
        effect
    }

    /// Lets go of what the log says arrived: a prompt it holds, or one an
    /// abort dropped (its text back in the input).
    fn settle_sent(&mut self) -> Vec<String> {
        let mut said = Vec::new();
        let reduced = &self.reduced;
        let input = &mut self.input;
        self.uncertain.retain(|s| match s.sent {
            Sent::Prompt(id) => match reduced.prompt(id) {
                Some(true) => false,
                Some(false) => {
                    input.put_back(s.draft.clone());
                    said.push("a prompt sent before was dropped by an abort; its text is back in the input".to_owned());
                    false
                }
                None => true,
            },
            Sent::Steer(_) => true,
        });
        said
    }

    /// Whether the log took prompt `id`: queued, or dropped since by an
    /// abort; not known yet.
    #[must_use]
    pub fn took(&self, id: PromptId) -> Option<bool> {
        self.reduced.prompt(id)
    }

    /// The session's title, or what it was first asked.
    #[must_use]
    pub fn title(&self) -> String {
        if let Some(title) = Titles::of(&self.view.state).shown() {
            return title.to_owned();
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

    /// The turn its worker runs. A turn the log left open with no worker
    /// running it was interrupted, and runs no more.
    #[must_use]
    pub fn running(&self) -> Option<TurnId> {
        match self.view.turn {
            TurnStatus::Running(turn) if self.worker != Worker::Stopped => Some(turn),
            _ => None,
        }
    }

    /// A turn the log left open with no worker running it.
    #[must_use]
    pub fn interrupted(&self) -> bool {
        self.worker == Worker::Stopped && matches!(self.view.turn, TurnStatus::Running(_))
    }

    /// The decision shown: the one chosen while it waits, else the one
    /// waiting longest; none unless a worker can take the answer.
    #[must_use]
    pub fn asking(&self) -> Option<&PendingApproval> {
        if self.worker == Worker::Stopped {
            return None;
        }
        let pending = &self.view.pending_approvals;
        self.choosing
            .request
            .and_then(|r| pending.iter().find(|a| a.request_id == r))
            .or_else(|| pending.first())
    }

    /// Which of its waiting decisions is shown, from 1, and how many wait.
    #[must_use]
    pub fn asking_place(&self) -> Option<(usize, usize)> {
        let shown = self.asking()?;
        let pending = &self.view.pending_approvals;
        let at = pending
            .iter()
            .position(|a| a.request_id == shown.request_id)?;
        Some((at + 1, pending.len()))
    }

    /// Shows the next (`on`) or previous waiting decision.
    fn turn_decision(&mut self, on: bool) {
        let Some((at, count)) = self.asking_place() else {
            return;
        };
        let next = if on {
            at % count
        } else {
            (at + count - 2) % count
        };
        self.choosing.request = Some(self.view.pending_approvals[next].request_id);
        self.settle_choosing();
    }

    /// Another decision shown (or the same asked again) starts from its
    /// first option and its first line.
    fn settle_choosing(&mut self) {
        let shown = self.asking().map(|a| (a.request_id, a.fence_epoch));
        if shown != self.choosing.shown {
            self.choosing = Choosing {
                request: shown.map(|(request, _)| request),
                shown,
                ..Choosing::default()
            };
        }
    }

    /// Only what changed since the view was last brought up to date: a
    /// streamed word costs its message, not the whole history.
    fn refresh(&mut self) {
        let changes = self.reduced.changes_since(self.rev);
        self.rev = changes.rev;
        self.view.apply(changes);
    }

    fn fold_here(&self) -> Option<Fold> {
        match self.current()? {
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
#[expect(
    clippy::struct_excessive_bools,
    reason = "each a fact of its own about the desk, none a state of another"
)]
pub struct Desk {
    pub sessions: BTreeMap<SessionId, Conversation>,
    pub focus: Focus,
    /// Where a sheet closes back to.
    pub back: Focus,
    /// The tabs and their panes.
    pub panes: Panes,
    /// Whether the sidebar shows beside the panes when there is room.
    pub sidebar: bool,
    /// The sidebar's cursor, by what it is on, and the row it was at.
    pub side: Option<Row>,
    pub(crate) side_at: usize,
    /// Folders whose rows are folded away, by key.
    pub collapsed: BTreeSet<String>,
    /// The letter that with Ctrl is the prefix.
    pub prefix: char,
    /// The prefix was pressed: the next key is a command.
    pub prefixed: bool,
    /// The host's terminals, by ID.
    pub terms: Vec<TermInfo>,
    /// The terminals have been listed at least once.
    pub terms_listed: bool,
    /// Why the terminals cannot be listed, while they cannot.
    pub terms_unavailable: Option<String>,
    /// The pane a shell asked for and not yet started goes to: it is
    /// shown there only if the pane still waits for it.
    pub starting: Option<PaneId>,
    /// The terminals shown, each watched while it shows.
    pub screens: BTreeMap<TermId, Shell>,
    /// Copy mode, on one terminal at a time.
    pub copying: Option<crate::copying::Copying>,
    /// The user's editor, which opens what a terminal's text is saved to.
    pub editor: Option<Vec<String>>,
    /// The desk takes the mouse (else the outer terminal selects).
    pub mouse: bool,
    /// Terminals' texts being saved, by job, each with where it came
    /// from: its editor opens beside it, if that still shows.
    exports: BTreeMap<u64, ExportFrom>,
    exports_asked: u64,
    /// A selection made with the mouse is copied as it is let go.
    pub copy_on_select: bool,
    /// The outer terminal's window has the focus, as it last said.
    pub window_focused: bool,
    /// The terminal last told it has the focus, through which attachment.
    focus_told: Option<(TermId, u64)>,
    /// The next key goes to the focused program, whatever it is.
    pub sending: bool,
    /// Keys held down whose presses a program heard, by the attachment
    /// that heard them: their repeats and releases go there, and only
    /// theirs. Kept only where the outer terminal reports releases.
    held: std::collections::HashMap<KeyCode, Held>,
    /// The outer terminal reports key releases and repeats.
    pub releases: bool,
    /// What the desk does of itself as it settles (releases for a program
    /// that lost the keys), for the loop to carry out.
    outbox: Vec<Effect>,
    /// What a mouse press went to, until its release.
    pub(crate) pressed: Option<crate::pointer::Pressed>,
    /// Attachments so far: each new one is told apart from the last.
    attaches: u64,
    /// The search, while it is open.
    pub search: Option<Search>,
    /// The command list, while it is open.
    pub commands: Option<crate::commands::Commands>,
    /// Sessions' changes, while a pane shows them.
    pub changes: BTreeMap<SessionId, crate::changes::Changes>,
    /// The `@` picker, while a query is typed in the editor.
    pub picker: Option<Picker>,
    /// Where the `@` of a query the picker was closed on is: it stays
    /// closed while that query is typed.
    dismissed: Option<(SessionId, usize)>,
    /// The last thing asked outside: answers to older ones are dropped.
    pub(crate) asked: u64,
    /// What went wrong, oldest first.
    pub troubles: Vec<crate::troubles::Trouble>,
    /// The trouble under the cursor of their sheet, from the newest.
    pub troubles_at: usize,
    /// How the timeline's cursor item lay at the last frame.
    /// The decision shown at the last frame.
    pub offered: Option<Offered>,
    /// The time, as of the last thing that happened.
    pub now: UnixMillis,
    /// Decisions sent and not yet gone from the session: not sent twice.
    deciding: BTreeSet<core_schema::ids::RequestId>,
    /// Text kept when the desk last closed, for sessions not yet read.
    restoring: BTreeMap<SessionId, crate::kept::Typed>,
    /// Text kept for sessions deleted since: kept until let go, as a copy
    /// to the clipboard cannot be known to have arrived.
    orphans: Vec<(SessionId, crate::kept::Typed)>,
    /// The start each terminal pane is bound to ([`TermInfo::created_ms`]):
    /// a number given since to another terminal never shows in it.
    starts: BTreeMap<TermId, u64>,
    /// Where the panes lay when last drawn: what a shell to come is sized
    /// for.
    pub panes_area: Option<ratatui::layout::Rect>,
    /// What the last frame painted; none before the first (a desk only a
    /// test drives), when nothing is held back.
    pub painted: Option<Painted>,
    /// Companion shells to come, and where each will show.
    pub companions: crate::companions::Companions,
    /// Every session has been read once.
    pub scanned: bool,
    /// Something was chosen by hand: the desk picks nothing itself.
    pub(crate) chosen: bool,
    /// Ctrl+Q was pressed while this many were being sent: pressed again
    /// next, with as many still being sent, the desk closes anyway.
    leaving: Option<usize>,
    /// What `leaving` was as the event being handled came: any key, click
    /// or paste disarms the warning, unless it is the second Ctrl+Q.
    warned: Option<usize>,
    /// The event being handled ran a command other than quitting: the
    /// warning is answered.
    pub(crate) commanded: bool,
    /// The key being handled is one held down: it quits nothing.
    repeating: bool,
    /// Moves made by hand so far ([`Desk::moved_by_hand`]).
    pub(crate) moves: u64,
    /// Closing, the last copy could not be written: the desk stayed open,
    /// and quitting now closes without it, until a copy is written.
    pub abandoning: bool,
    /// Why the last copy of what the desk keeps could not be written,
    /// until one is.
    pub copy_failed: Option<String>,
    /// The journal's latest revision written: 0, what was read at the start.
    written: u64,
    pub quit: bool,
    /// What the last key did that is worth saying, until the next key.
    pub note: Option<String>,
    /// The note said where a file was saved: that note, and where in it
    /// the path is (cut in its middle when it does not fit, never lost).
    pub note_path: Option<(String, std::ops::Range<usize>)>,
    /// The last file saved, whole: copied on asking, never a trouble.
    pub saved_path: Option<String>,
    /// Sessions' lifecycle, asked of collied.
    pub lifecycle: crate::lifecycle::Lifecycle,
    /// The data directory.
    pub root: std::path::PathBuf,
    /// Where the desk was started: a new session's folder when no session
    /// is at hand.
    pub here: String,
}

impl Default for Desk {
    fn default() -> Self {
        Self::with_prefix('b')
    }
}

impl Desk {
    /// A desk whose prefix is Ctrl with `prefix`.
    #[must_use]
    pub fn with_prefix(prefix: char) -> Self {
        Self {
            sessions: BTreeMap::new(),
            focus: Focus::Sidebar,
            back: Focus::Sidebar,
            panes: Panes::default(),
            sidebar: true,
            side: None,
            side_at: 0,
            collapsed: BTreeSet::new(),
            prefix,
            prefixed: false,
            terms: Vec::new(),
            terms_listed: false,
            terms_unavailable: None,
            starting: None,
            screens: BTreeMap::new(),
            copying: None,
            editor: None,
            mouse: true,
            copy_on_select: false,
            window_focused: true,
            focus_told: None,
            sending: false,
            held: std::collections::HashMap::new(),
            releases: false,
            exports: BTreeMap::new(),
            exports_asked: 0,
            outbox: Vec::new(),
            pressed: None,
            attaches: 0,
            search: None,
            commands: None,
            changes: BTreeMap::new(),
            picker: None,
            dismissed: None,
            asked: 0,
            troubles: Vec::new(),
            troubles_at: 0,
            offered: None,
            now: UnixMillis(0),
            deciding: BTreeSet::new(),
            restoring: BTreeMap::new(),
            orphans: Vec::new(),
            starts: BTreeMap::new(),
            panes_area: None,
            painted: None,
            companions: crate::companions::Companions::default(),
            scanned: false,
            chosen: false,
            leaving: None,
            warned: None,
            repeating: false,
            moves: 0,
            abandoning: false,
            commanded: false,
            copy_failed: None,
            written: 0,
            quit: false,
            note: None,
            note_path: None,
            saved_path: None,
            lifecycle: crate::lifecycle::Lifecycle::default(),
            root: std::path::PathBuf::new(),
            here: String::new(),
        }
    }

    /// The session the focused pane shows, as a conversation or its
    /// changes.
    #[must_use]
    pub fn selected(&self) -> Option<SessionId> {
        match self.panes.leaf() {
            Leaf::Conversation(id) | Leaf::Changes(id) => Some(id),
            Leaf::Terminal(_) | Leaf::Empty => None,
        }
    }

    /// The conversation the focused pane shows.
    #[must_use]
    pub fn conversation(&self) -> Option<&Conversation> {
        match self.panes.leaf() {
            Leaf::Conversation(id) => self.sessions.get(&id),
            _ => None,
        }
    }

    fn conversation_mut(&mut self) -> Option<&mut Conversation> {
        match self.panes.leaf() {
            Leaf::Conversation(id) => self.sessions.get_mut(&id),
            _ => None,
        }
    }

    /// The terminal the focused pane shows.
    #[must_use]
    pub fn focused_term(&self) -> Option<TermId> {
        match self.panes.leaf() {
            Leaf::Terminal(term) => Some(term),
            _ => None,
        }
    }

    /// A call to a worker failed: a decision sent may be made again.
    pub fn call_failed(&mut self, why: String) {
        self.trouble(why);
    }

    /// Deciding `request` failed: it can be decided again.
    pub fn undecided(&mut self, request: core_schema::ids::RequestId, why: String) {
        self.deciding.remove(&request);
        self.trouble(why);
    }

    /// What the feed said of a session's worker.
    fn worker_update(&mut self, update: Update) {
        match update {
            Update::Live {
                session,
                generation,
                ..
            } => {
                if let Some(tab) = self.sessions.get_mut(&session) {
                    tab.worker = Worker::Joining;
                    tab.follow = Some(generation);
                }
            }
            Update::CaughtUp {
                session,
                generation,
            } => {
                if let Some(tab) = self
                    .sessions
                    .get_mut(&session)
                    .filter(|t| t.follow == Some(generation))
                {
                    tab.worker = Worker::Live;
                }
            }
            Update::Stopped {
                session,
                generation,
                why,
            } => {
                let Some(tab) = self
                    .sessions
                    .get_mut(&session)
                    .filter(|t| t.follow.is_none_or(|f| f == generation))
                else {
                    return;
                };
                tab.worker = Worker::Stopped;
                tab.follow = None;
                // What it streamed and never persisted goes with it.
                tab.reduced = std::mem::take(&mut tab.reduced).without_live();
                tab.refresh();
                if let Some(why) = why {
                    let title = tab.title();
                    self.trouble(format!("“{title}”: {why}"));
                }
            }
            _ => {}
        }
    }

    /// Takes in what the feed said at `now`.
    pub fn update(&mut self, update: Update, now: UnixMillis) -> Vec<Effect> {
        let mut effects = self.take_update(update, now);
        self.lifecycle_settle();
        let said: Vec<(SessionId, String)> = self
            .sessions
            .iter_mut()
            .filter(|(_, tab)| !tab.uncertain.is_empty())
            .flat_map(|(id, tab)| tab.settle_sent().into_iter().map(|s| (*id, s)))
            .collect();
        for (session, text) in said {
            self.trouble_in(crate::troubles::Scope::Session(session), text);
        }
        effects.extend(self.follow_changes());
        self.settle();
        effects
    }

    /// A session deleted, here or elsewhere.
    fn removed(&mut self, session: SessionId) {
        let Some(tab) = self.sessions.get_mut(&session) else {
            return;
        };
        if self.picker.as_ref().is_some_and(|p| p.session == session) {
            self.picker = None;
        }
        // What was sent for it and not known to have arrived is
        // kept apart, answers to come too.
        let sending: Vec<Submission> = tab
            .uncertain
            .drain(..)
            .chain(tab.in_flight.drain(..))
            .chain(tab.committing.drain(..).map(|c| c.submission))
            .collect();
        // A pane that showed it says it is gone, and keys meant for
        // it never go to another.
        if tab.input.is_empty() {
            self.sessions.remove(&session);
        } else {
            tab.gone = true;
            tab.worker = Worker::Stopped;
            let title = tab.title();
            self.trouble_in(
                crate::troubles::Scope::Session(session),
                format!(
                    "“{title}” was deleted elsewhere; what you typed for it is kept there, \
                     and with the text kept apart"
                ),
            );
        }
        if !sending.is_empty() {
            self.orphan(session).sending.extend(sending);
        }
        if self.has_orphans() {
            self.trouble(orphans_said(self.kept_apart().len()));
        }
    }

    fn take_update(&mut self, update: Update, now: UnixMillis) -> Vec<Effect> {
        match update {
            Update::Loaded(loaded) => {
                let session = loaded.origin.session;
                let crate::feed::Loaded {
                    origin,
                    reduced,
                    touched,
                } = *loaded;
                self.sessions
                    .insert(session, Conversation::new(origin, reduced, touched));
                self.restore_into(session);
                // A session new to a host read through fills a desk that
                // shows nothing and where nothing was chosen.
                if self.scanned {
                    self.choose_first();
                }
            }
            Update::Removed(session) => self.removed(session),
            update @ (Update::Live { .. } | Update::CaughtUp { .. } | Update::Stopped { .. }) => {
                self.worker_update(update);
            }
            Update::Said {
                session,
                generation,
                body,
            } => {
                let Some(tab) = self.sessions.get_mut(&session) else {
                    return Vec::new();
                };
                // Live text of an older follow is not this one's; events
                // persisted are the log's, whoever brings them.
                if !matches!(*body, LiveBody::Event(_)) && tab.follow != Some(generation) {
                    return Vec::new();
                }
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
                self.deciding.retain(|request| {
                    self.sessions.values().any(|t| {
                        t.view
                            .pending_approvals
                            .iter()
                            .any(|a| a.request_id == *request)
                    })
                });
                return effects;
            }
            Update::Trouble(what) => self.trouble(what),
            Update::Ready => {
                self.scanned = true;
                self.choose_first();
            }
            Update::Scanned(listed) => self.restored(&listed),
        }
        Vec::new()
    }

    /// Takes in a key: after the prefix, a command; else it goes where
    /// the focus is.
    pub fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let before = self.whereabouts();
        let effects = self.key_taken(key);
        self.moved_by_hand(&before);
        effects
    }

    /// Where the user is: the keys and the panes. What changes it as they
    /// type, click or paste is a move by hand; what the desk changes of it
    /// itself (a session that came taking the keys) is not.
    pub(crate) fn whereabouts(&self) -> (Focus, Panes) {
        (self.focus, self.panes.clone())
    }

    /// An event by hand ended: moved from `before`, it is counted, and what
    /// waits on the desk staying as it was waits from now on.
    pub(crate) fn moved_by_hand(&mut self, before: &(Focus, Panes)) {
        if *before != self.whereabouts() {
            self.moves += 1;
        }
        self.companions.moved(self.moves);
    }

    fn key_taken(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.kind == KeyEventKind::Release {
            return self.released(key);
        }
        if self.releases && !self.owns_repeat(key) {
            return Vec::new();
        }
        self.note = None;
        // The quit warning holds through the prefix, the command palette
        // and a key held down (which confirms nothing); anything else, or
        // another command, answers it.
        let armed = self.leaving.take();
        let repeat = key.kind == KeyEventKind::Repeat;
        let quiet = repeat
            || self.prefixed
            || self.focus == Focus::Commands
            || (!self.sending && self.is_prefix(key));
        self.warned = if repeat { None } else { armed };
        self.repeating = repeat;
        self.commanded = false;
        let effects = if std::mem::take(&mut self.sending) {
            if self.shell_ready() {
                self.shell_key(key)
            } else {
                self.note =
                    Some("Nothing was sent: the program no longer has the keys.".to_owned());
                Vec::new()
            }
        } else if std::mem::take(&mut self.prefixed) {
            self.pressed_as(key, Held::Swallowed);
            self.prefixed_key(key)
        } else if self.is_prefix(key) {
            self.pressed_as(key, Held::Swallowed);
            self.prefixed = true;
            Vec::new()
        } else {
            // The desk's, unless a program hears it (which says so).
            self.pressed_as(
                key,
                Held::Desk {
                    focus: self.focus,
                    pane: self.panes.focused(),
                    moves: self.moves,
                },
            );
            self.route(key)
        };
        if quiet && !self.commanded && !self.quit && self.leaving.is_none() {
            self.leaving = armed;
        }
        self.settle();
        self.copying(effects)
    }

    /// Copies said as what they are: asked of the terminal, which cannot
    /// say whether it did; nothing, or too much for it, not asked at all.
    /// `text` to copy, said as any copy is.
    pub(crate) fn copied(&mut self, text: String) -> Vec<Effect> {
        self.copying(vec![Effect::Copy(text)])
    }

    fn copying(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
        // In copy mode `w` is a word: `E` saves.
        let save = if self.focus == Focus::Copy { 'E' } else { 'w' };
        effects
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Copy(text) if text.is_empty() => {
                    self.note = Some("Nothing to copy here.".to_owned());
                    None
                }
                Effect::Copy(text) if text.len() > COPY_MOST => {
                    self.note = Some(format!(
                        "Too long for the terminal's clipboard ({} characters): {save} saves it to a file.",
                        text.chars().count()
                    ));
                    None
                }
                Effect::Copy(text) => {
                    self.note = Some(format!(
                        "Asked the terminal to copy {} characters; one that does not take OSC 52 copies nothing: {save} saves it to a file.",
                        text.chars().count()
                    ));
                    Some(Effect::Copy(text))
                }
                effect => Some(effect),
            })
            .collect()
    }

    /// Says `path` was saved, then `after`: the path whole, kept to copy.
    fn said_saved(&mut self, path: &str, after: &str) {
        let before = "Saved to ";
        let note = format!("{before}{path}{after}");
        self.note_path = Some((note.clone(), before.len()..before.len() + path.len()));
        self.note = Some(note);
        self.saved_path = Some(path.to_owned());
    }

    /// Copies the last saved file's path, whole.
    pub(crate) fn copy_saved_path(&mut self) -> Vec<Effect> {
        match self.saved_path.clone() {
            Some(path) => self.copied(path),
            None => Vec::new(),
        }
    }

    /// Where what was saved went, or why it could not be.
    pub fn saved(&mut self, saved: Result<String, String>) {
        match saved {
            Ok(path) => self.said_saved(&path, ""),
            Err(why) => self.trouble(format!("could not save: {why}")),
        }
    }

    /// After anything: the focus on a part of what the focused pane shows,
    /// terminals watched as they show, the picker only with its editor,
    /// changes only while a pane shows them.
    pub fn settle(&mut self) {
        if !self.focus.is_sheet() && self.focus != Focus::Sidebar {
            self.focus = self.fitting(self.focus);
        }
        if self.focus.is_sheet() && self.back != Focus::Sidebar {
            self.back = self.fitting(self.back);
        }
        if self.focus != Focus::Input {
            self.picker = None;
            self.dismissed = None;
        }
        let panes = &self.panes;
        self.changes
            .retain(|session, _| panes.find(Leaf::Changes(*session)).is_some());
        for tab in self.sessions.values_mut() {
            tab.settle_choosing();
        }
        // Keys let go first, while what they were pressed into is known:
        // a pane closed still hears its keys released.
        self.let_go();
        self.prune_gone();
        self.watch();
    }

    /// `focus`, if it is a part of what the focused pane shows; else the
    /// part it starts on.
    pub(crate) fn fitting(&self, focus: Focus) -> Focus {
        match self.panes.leaf() {
            // Gone from the host: nothing of it takes keys.
            Leaf::Conversation(id) if !self.sessions.contains_key(&id) => Focus::Timeline,
            Leaf::Conversation(id) => match focus {
                Focus::Timeline | Focus::Input => focus,
                Focus::Decision
                    if self
                        .sessions
                        .get(&id)
                        .and_then(Conversation::asking)
                        .is_some() =>
                {
                    focus
                }
                _ => Focus::Timeline,
            },
            Leaf::Terminal(t) if self.copying.as_ref().is_some_and(|c| c.term == t) => Focus::Copy,
            Leaf::Terminal(_) => Focus::Shell,
            Leaf::Changes(_) => Focus::Changes,
            Leaf::Empty => Focus::Blank,
        }
    }

    /// The keys go to the focused pane.
    pub(crate) fn keys_to_pane(&mut self) {
        self.focus = self.fitting(Focus::Timeline);
    }

    /// Opens the sheet `sheet` over the panes; closed, it goes back to
    /// where the keys were.
    pub(crate) fn open_sheet(&mut self, sheet: Focus) {
        if !self.focus.is_sheet() {
            self.back = self.focus;
        }
        if sheet != Focus::Search {
            self.search = None;
        }
        if sheet != Focus::Commands {
            self.commands = None;
        }
        if sheet != Focus::Lifecycle {
            self.lifecycle_aside();
        }
        self.focus = sheet;
    }

    pub(crate) fn close_sheet(&mut self) {
        self.focus = self.back;
    }

    pub(crate) fn open_search(&mut self) {
        if self.search.is_none() {
            // A number of its own: answers to a search closed before,
            // even one just asked, never match.
            self.asked += 1;
            self.search = Some(Search {
                asked: self.asked,
                answered: self.asked,
                ..Search::default()
            });
        }
        self.open_sheet(Focus::Search);
    }

    /// Starts a shell in the folder at hand, for the focused pane when it
    /// is empty, else for a new one beside it.
    pub(crate) fn new_shell(&mut self) -> Vec<Effect> {
        self.shell_beside(Vec::new())
    }

    /// Starts `argv` (the user's shell, when empty) as `new_shell` does.
    fn shell_beside(&mut self, argv: Vec<String>) -> Vec<Effect> {
        let cwd = self.folder_here();
        if self.panes.leaf() != Leaf::Empty {
            self.panes.split(crate::layout::Split::Columns);
        }
        self.starting = Some(self.panes.focused());
        self.keys_to_pane();
        vec![Effect::RunShell { cwd, argv }]
    }

    /// The terminals shown and running are watched; one no longer shown is
    /// let go of, and watched afresh when it shows again. One that ended
    /// while shown keeps its last screen while it shows.
    fn watch(&mut self) {
        self.bind_starts();
        let visible: BTreeSet<TermId> = self
            .panes
            .visible()
            .into_iter()
            .filter_map(|(_, leaf)| match leaf {
                Leaf::Terminal(term) => Some(term),
                _ => None,
            })
            .collect();
        let held: BTreeSet<TermId> = self
            .panes
            .leaves
            .values()
            .filter_map(|leaf| match leaf {
                Leaf::Terminal(term) => Some(*term),
                _ => None,
            })
            .collect();
        self.screens.retain(|term, _| held.contains(term));
        for (term, shell) in &mut self.screens {
            shell.shown = visible.contains(term);
        }
        if self
            .copying
            .as_ref()
            .is_some_and(|c| !self.screens.get(&c.term).is_some_and(|s| s.shown))
        {
            self.copying = None;
        }
        for term in held {
            let Some(&created_ms) = self.starts.get(&term) else {
                continue;
            };
            let Some(info) = self
                .terms
                .iter()
                .find(|t| t.id == term && t.created_ms == created_ms)
            else {
                continue;
            };
            if self.screens.contains_key(&term) {
                continue;
            }
            // Ended before it was shown: read back once shown, never
            // watched.
            let (ended, read) = match &info.state {
                TermState::Live => (None, None),
                TermState::Finished(_) if !visible.contains(&term) => continue,
                TermState::Finished(exit) => {
                    (Some(exit.reason.clone()), Some((info.cols, info.rows)))
                }
            };
            self.attaches += 1;
            self.screens.insert(
                term,
                Shell {
                    term,
                    created_ms,
                    attach: self.attaches,
                    screen: None,
                    drawn: false,
                    ended,
                    again: None,
                    losses: 0,
                    silent: false,
                    images: Vec::new(),
                    read,
                    shown: visible.contains(&term),
                },
            );
        }
    }

    /// The start each terminal pane shows: bound, else listed under its
    /// number.
    fn shown_starts(&self) -> Vec<(TermId, u64)> {
        let held: BTreeSet<TermId> = self
            .panes
            .leaves
            .values()
            .filter_map(|leaf| match leaf {
                Leaf::Terminal(term) => Some(*term),
                _ => None,
            })
            .collect();
        held.into_iter()
            .filter_map(|term| {
                let created = self.starts.get(&term).copied().or_else(|| {
                    self.terms
                        .iter()
                        .find(|t| t.id == term)
                        .map(|t| t.created_ms)
                })?;
                Some((term, created))
            })
            .collect()
    }

    /// Binds each terminal pane to the start listed under its number, once;
    /// forgets the starts of terminals no pane holds.
    fn bind_starts(&mut self) {
        let held: BTreeSet<TermId> = self
            .panes
            .leaves
            .values()
            .filter_map(|leaf| match leaf {
                Leaf::Terminal(term) => Some(*term),
                _ => None,
            })
            .collect();
        self.starts.retain(|term, _| held.contains(term));
        for term in held {
            if let Some(info) = self.terms.iter().find(|t| t.id == term) {
                self.starts.entry(term).or_insert(info.created_ms);
            }
        }
    }

    /// Empties every pane whose terminal's number another terminal holds
    /// now: it is never shown, typed into or taken for the one gone.
    fn check_starts(&mut self) {
        let moved: Vec<TermId> = self
            .starts
            .iter()
            .filter(|(term, created)| {
                self.terms
                    .iter()
                    .any(|t| t.id == **term && t.created_ms != **created)
            })
            .map(|(term, _)| *term)
            .collect();
        for term in moved {
            self.starts.remove(&term);
            self.screens.remove(&term);
            for leaf in self.panes.leaves.values_mut() {
                if *leaf == Leaf::Terminal(term) {
                    *leaf = Leaf::Empty;
                }
            }
            self.trouble(format!(
                "terminal {} is another terminal now: the one shown is gone, its pane is empty",
                term.0
            ));
        }
    }

    /// The terminals to watch now, each with its attachment.
    #[must_use]
    pub fn watched(&self) -> BTreeMap<TermId, (u64, u64)> {
        self.screens
            .values()
            .filter(|s| s.ended.is_none() && s.again.is_none())
            .map(|s| (s.term, (s.attach, s.created_ms)))
            .collect()
    }

    /// The terminals that ended before they were shown, to read back:
    /// each with its attachment and the size it last had, until its
    /// screen is drawn.
    #[must_use]
    pub fn read_backs(&self) -> BTreeMap<TermId, (u64, u16, u16)> {
        self.screens
            .values()
            .filter(|s| !s.drawn)
            .filter_map(|s| s.read.map(|(cols, rows)| (s.term, (s.attach, cols, rows))))
            .collect()
    }

    /// The terminals whose engines are kept, each for its attachment:
    /// those watched, and those that ended while shown, whose last screen
    /// and history stay readable.
    #[must_use]
    pub fn engines(&self) -> BTreeMap<TermId, (u64, bool)> {
        self.screens
            .values()
            .map(|s| (s.term, (s.attach, s.shown)))
            .collect()
    }

    /// The attachment `term`'s screen is drawn through, once it is and
    /// while it runs.
    #[must_use]
    pub fn drawn(&self, term: TermId) -> Option<u64> {
        self.screens
            .get(&term)
            .filter(|s| s.drawn && s.ended.is_none() && s.again.is_none())
            .map(|s| s.attach)
    }

    /// `term`'s screen as shown, and the attachment it came through.
    #[must_use]
    pub fn screen_of(&self, term: TermId) -> Option<(u64, &TermSnapshot)> {
        let shell = self.screens.get(&term)?;
        Some((shell.attach, shell.screen.as_ref()?))
    }

    /// Closes the desk; while something is being sent, only when asked
    /// twice (what was being sent is kept either way).
    pub(crate) fn leave(&mut self) {
        // Held down, Ctrl+Q would close the desk as what holds it settles.
        if self.repeating {
            return;
        }
        if self.abandoning {
            self.quit = true;
            return;
        }
        let sending: usize = self.sessions.values().map(Conversation::sending).sum();
        // Counted with what is at stake, so a change asks again.
        let at_stake = sending + usize::from(self.copy_failed.is_some());
        if at_stake == 0 || self.warned == Some(at_stake) {
            self.quit = true;
            return;
        }
        self.leaving = Some(at_stake);
        let mut why = Vec::new();
        if sending > 0 {
            why.push(format!(
                "{sending} sent and not yet answered (it comes back into its input next time)"
            ));
        }
        if let Some(failed) = &self.copy_failed {
            why.push(format!("what you typed could not be kept ({failed})"));
        }
        self.trouble(format!("{}; quit again to close anyway", why.join("; ")));
    }

    /// Closing, the last copy could not be written (`why`): the desk stays
    /// open and says so; quitting again closes without it.
    pub fn unkept_at_close(&mut self, why: String) {
        self.quit = false;
        self.leaving = None;
        self.abandoning = true;
        self.trouble(format!(
            "what you typed could not be kept ({why}): the desk stays open; quit again to close \
             without it"
        ));
        self.copy_failed = Some(why);
    }

    /// A click: the quit warning is answered by something else.
    pub(crate) fn disarm_leaving(&mut self) {
        self.leaving = None;
    }

    fn prune_gone(&mut self) {
        let panes = &self.panes;
        self.sessions.retain(|id, tab| {
            !tab.gone || !tab.input.is_empty() || panes.is_visible(Leaf::Conversation(*id))
        });
    }

    fn route(&mut self, key: KeyEvent) -> Vec<Effect> {
        match self.focus {
            Focus::Shell => return self.shell_key(key),
            Focus::Copy => return self.copy_key(key),
            Focus::Search => return self.search_key(key),
            Focus::Commands => return self.commands_key(key),
            Focus::Troubles => return self.troubles_key(key),
            Focus::Lifecycle => return self.lifecycle_key(key),
            Focus::Changes => return self.changes_key(key),
            Focus::Decision => {
                if let Some(effects) = self.decision_key(key) {
                    return effects;
                }
            }
            Focus::Input if self.picker.is_some() => {
                if let Some(effects) = self.picker_key(key) {
                    return effects;
                }
            }
            _ => {}
        }
        if let Some(effects) = self.desk_key(key) {
            return effects;
        }
        match self.focus {
            Focus::Sidebar => self.sidebar_key(key),
            Focus::Timeline => self.timeline_key(key),
            Focus::Input => {
                if let Leaf::Conversation(session) = self.panes.leaf()
                    && !self.editor_painted(session)
                {
                    self.note = Some("Nothing was typed: the editor is not on screen.".to_owned());
                    return Vec::new();
                }
                let mut effects = self.input_key(key);
                effects.extend(self.follow_query());
                effects
            }
            Focus::Blank if key.code == KeyCode::Enter => {
                self.sidebar = true;
                self.focus = Focus::Sidebar;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn desk_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let effects = match key.code {
            KeyCode::Char('f') if ctrl => {
                self.open_search();
                Vec::new()
            }
            KeyCode::Char('q') if ctrl => {
                self.leave();
                Vec::new()
            }
            // To the decision that runs out first, wherever it is.
            KeyCode::Char('o') if ctrl => {
                self.go_to_waiting();
                Vec::new()
            }
            // In an editor holding text, Ctrl+C stops nothing.
            KeyCode::Char('c')
                if ctrl
                    && matches!(self.focus, Focus::Timeline | Focus::Input | Focus::Decision)
                    && !(self.focus == Focus::Input
                        && self.conversation().is_some_and(|t| !t.input.is_empty())) =>
            {
                self.cancel()
            }
            // Round the sidebar and the focused pane's parts.
            KeyCode::Tab | KeyCode::BackTab => {
                let mut ring = vec![Focus::Sidebar];
                match self.panes.leaf() {
                    Leaf::Conversation(_) => {
                        ring.push(Focus::Timeline);
                        if self.conversation().and_then(Conversation::asking).is_some() {
                            ring.push(Focus::Decision);
                        }
                        ring.push(Focus::Input);
                    }
                    _ => ring.push(self.fitting(Focus::Timeline)),
                }
                // Only parts it shows now: a session still coming has no
                // input yet, and Tab would land back where it was.
                ring.retain(|f| *f == Focus::Sidebar || self.fitting(*f) == *f);
                ring.dedup();
                let at = ring.iter().position(|f| *f == self.focus).unwrap_or(0);
                let step = if key.code == KeyCode::Tab {
                    1
                } else {
                    ring.len() - 1
                };
                self.focus = ring[(at + step) % ring.len()];
                if self.focus == Focus::Sidebar {
                    self.sidebar = true;
                }
                Vec::new()
            }
            // Bare in the decision; elsewhere with Alt, so a key meant to
            // review or type never decides.
            KeyCode::Char(digit @ '1'..='9')
                if self.focus == Focus::Decision
                    || (alt && matches!(self.focus, Focus::Timeline | Focus::Input)) =>
            {
                // A held key decides nothing more.
                if key.kind == KeyEventKind::Repeat {
                    Vec::new()
                } else {
                    self.decide(digit)?
                }
            }
            _ => return None,
        };
        Some(effects)
    }

    pub(crate) fn go_to_waiting(&mut self) {
        let Some(session) = self.waiting_sessions().first().copied() else {
            self.trouble("no decision is waiting".to_owned());
            return;
        };
        self.search = None;
        self.commands = None;
        self.chosen = true;
        self.panes.show(Leaf::Conversation(session));
        self.focus = Focus::Decision;
    }

    #[must_use]
    pub fn waiting(&self) -> usize {
        self.waiting_sessions().len()
    }

    /// A key while a decision has the keys: moving through its options and
    /// its fellow decisions, or deciding; `None` for one it does not take.
    fn decision_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        // What the last frame offered no longer is once the cursor or the
        // box moves: nothing is decided on it until the next frame.
        if matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Char('k' | 'j')
                | KeyCode::PageUp
                | KeyCode::PageDown
        ) {
            self.offered = None;
        }
        let tab = self.conversation_mut()?;
        let options = tab.asking()?.context.options.len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                tab.choosing.option = tab.choosing.option.saturating_sub(1);
                tab.choosing.moved = true;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                tab.choosing.option = (tab.choosing.option + 1).min(options.saturating_sub(1));
                tab.choosing.moved = true;
            }
            // The box alone: the cursor stays.
            KeyCode::PageUp | KeyCode::PageDown => {
                let view = &mut tab.choosing.view;
                let page = view.rows.saturating_sub(1).max(1);
                view.top = if key.code == KeyCode::PageUp {
                    view.top.saturating_sub(page)
                } else {
                    view.top + page
                };
            }
            KeyCode::Left | KeyCode::Char('h') => tab.turn_decision(false),
            KeyCode::Right | KeyCode::Char('l') => tab.turn_decision(true),
            KeyCode::Esc => self.focus = Focus::Timeline,
            KeyCode::Enter if key.kind != KeyEventKind::Repeat => {
                let option = tab.choosing.option;
                let decided = self.decide_option(option, false);
                // Not on screen now: Enter brings it back, and does no more.
                if decided.is_empty()
                    && let Some(tab) = self.conversation_mut()
                {
                    tab.choosing.moved = true;
                }
                return Some(decided);
            }
            KeyCode::Char(digit @ '1'..='9') if key.kind != KeyEventKind::Repeat => {
                let option = usize::try_from(digit.to_digit(10)?).ok()? - 1;
                return Some(self.decide_option(option, true));
            }
            _ => return None,
        }
        Some(Vec::new())
    }

    pub fn paste(&mut self, text: &str) -> Vec<Effect> {
        let before = self.whereabouts();
        let effects = self.paste_taken(text);
        self.moved_by_hand(&before);
        effects
    }

    fn paste_taken(&mut self, text: &str) -> Vec<Effect> {
        self.leaving = None;
        let effects = match self.focus {
            Focus::Shell => {
                if let Some(term) = self.focused_term().filter(|_| self.shell_ready()) {
                    vec![Effect::ShellInput {
                        term,
                        bytes: keys::paste(text, self.modes()),
                    }]
                } else {
                    self.note = Some(self.not_ready());
                    Vec::new()
                }
            }
            // A query is one line.
            Focus::Search => match &mut self.search {
                Some(search) => {
                    search
                        .query
                        .insert_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
                    self.asked += 1;
                    search.ask(self.asked)
                }
                None => Vec::new(),
            },
            Focus::Lifecycle => self.lifecycle_paste(text),
            Focus::Commands => {
                if let Some(commands) = &mut self.commands {
                    commands
                        .query
                        .insert_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
                    commands.cursor = 0;
                }
                Vec::new()
            }
            // Into the editor of the conversation in view, if it is on
            // screen.
            Focus::Timeline | Focus::Input => {
                let painted = match self.panes.leaf() {
                    Leaf::Conversation(session) => self.editor_painted(session),
                    _ => false,
                };
                if !painted {
                    self.note = Some("Nothing was pasted: the editor is not on screen.".to_owned());
                } else if let Some(conversation) = self.conversation_mut().filter(|t| !t.gone) {
                    conversation.input.insert_str(text);
                    self.focus = Focus::Input;
                }
                self.follow_query()
            }
            _ => Vec::new(),
        };
        self.settle();
        effects
    }

    /// Opens, follows or closes the picker as the editor's `@` query is
    /// typed, asking for the files of each new query.
    fn follow_query(&mut self) -> Vec<Effect> {
        let query = (self.focus == Focus::Input)
            .then(|| self.conversation())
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
                    .conversation()
                    .and_then(|t| t.input.query())
                    .map(|q| q.range.start);
                self.dismissed = at.map(|at| (session, at));
            }
            KeyCode::Tab | KeyCode::Enter
                if !key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                // Only an answer to what is typed now is picked; until it
                // comes, or when nothing matched, Enter waits (Escape closes
                // the picker to send the text as it is).
                if picker.answered != Some(picker.asked) {
                    return Some(Vec::new());
                }
                let Some(hit) = picker.hits.get(picker.cursor).cloned() else {
                    return Some(Vec::new());
                };
                // Only the file the last frame showed under the cursor.
                let painted = self.painted.as_ref().is_none_or(|p| {
                    p.pick.as_ref().is_some_and(|pick| {
                        pick.session == picker.session
                            && pick.asked == picker.asked
                            && pick.root == hit.root
                            && pick.path == hit.path
                    })
                });
                if !painted {
                    return Some(Vec::new());
                }
                let shown = picker.shown(&hit);
                let file = core_schema::prompt::FileRef::Workspace {
                    root: u8::try_from(hit.root).ok()?,
                    path: hit.path,
                };
                let tab = self.conversation_mut()?;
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
        picker.answered = Some(asked);
        picker.roots = roots;
        picker.hits = found.hits;
        picker.complete = found.complete;
        picker.cursor = picker.cursor.min(picker.hits.len().saturating_sub(1));
    }

    fn cancel(&mut self) -> Vec<Effect> {
        let Some(tab) = self.conversation() else {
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

    /// Picks option `digit` of the decision shown.
    fn decide(&mut self, digit: char) -> Option<Vec<Effect>> {
        let index = usize::try_from(digit.to_digit(10)?).ok()?.checked_sub(1)?;
        self.conversation()?.asking()?;
        Some(self.decide_option(index, true))
    }

    /// Picks option `index` of the decision shown: only one the last frame
    /// showed (whole, when picked by its number), not past its time, and
    /// not sent already.
    fn decide_option(&mut self, index: usize, by_number: bool) -> Vec<Effect> {
        let now = self.now;
        let Some(tab) = self.conversation() else {
            return Vec::new();
        };
        let Some(approval) = tab.asking() else {
            return Vec::new();
        };
        let Some(option) = approval.context.options.get(index) else {
            return Vec::new();
        };
        // By number, only with all of it on screen at once; by Enter, only
        // what was read, and only the option painted under the cursor (a
        // cursor moved since waits for the next frame).
        let shown = self.offered.as_ref().is_some_and(|o| {
            o.session == tab.origin.session
                && o.request == approval.request_id
                && o.fence == approval.fence_epoch
                && if by_number {
                    o.whole
                } else {
                    o.seen && o.option.as_deref() == Some(option.id.as_str())
                }
        });
        if !shown || self.deciding.contains(&approval.request_id) {
            return Vec::new();
        }
        if now >= approval.context.expires_at {
            self.trouble("that decision is past its time".to_owned());
            return Vec::new();
        }
        let (session, approval, option) = (tab.origin.session, approval.clone(), option.id.clone());
        self.deciding.insert(approval.request_id);
        vec![Effect::Resolve {
            session,
            approval,
            option,
        }]
    }

    /// The time is `now`.
    pub fn tick(&mut self, now: UnixMillis) {
        self.now = now;
        // Terminals lost and still running are watched again once due,
        // through a new attachment; the last screen shows meanwhile.
        for shell in self.screens.values_mut() {
            if shell.again.is_some_and(|at| now >= at) {
                self.attaches += 1;
                shell.attach = self.attaches;
                shell.drawn = false;
                shell.silent = false;
                shell.ended = None;
                shell.again = None;
            }
        }
    }

    /// When the desk next has something to do of itself, if anything.
    #[must_use]
    pub fn due(&self) -> Option<UnixMillis> {
        let now = self.now;
        // A decision shown: when its countdown next reads otherwise.
        let countdowns = self
            .sessions
            .iter()
            .filter(|(id, _)| self.panes.is_visible(Leaf::Conversation(**id)))
            .filter_map(|(_, tab)| tab.asking())
            .map(|a| a.context.expires_at)
            .filter(|until| until.0 != u64::MAX && *until > now)
            .map(|until| {
                let left = until.0 - now.0;
                let unit = match left {
                    l if l < 60_000 => 1_000,
                    l if l < 3_600_000 => 60_000,
                    _ => 3_600_000,
                };
                UnixMillis((now.0 + left % unit + 1).min(until.0))
            });
        // What waits for its copy: when it is to be said.
        let committing = self
            .sessions
            .values()
            .filter_map(Conversation::committing_since)
            .map(|since| UnixMillis(since.0 + COMMIT_QUIET))
            .filter(|at| *at > now);
        self.screens
            .values()
            .filter_map(|s| s.again)
            .chain(countdowns)
            .chain(committing)
            .min()
    }

    fn timeline_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(tab) = self.conversation_mut() else {
            return Vec::new();
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = tab.reading.page();
        let half = (page / 2).max(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => tab.step(-1),
            KeyCode::Down | KeyCode::Char('j') => tab.step(1),
            // A page with two rows kept, or half a page as in less.
            KeyCode::PageDown => tab.scroll(page),
            KeyCode::Char('d') if ctrl => tab.scroll(half),
            KeyCode::PageUp => tab.scroll(-page),
            KeyCode::Char('u') if ctrl => tab.scroll(-half),
            KeyCode::Home | KeyCode::Char('g') => {
                let first = tab.shown().next().map(TimelineItem::key);
                if let Some(first) = first {
                    tab.reading.top = Some(crate::reading::Top {
                        key: first.clone(),
                        index: 0,
                        row: 0,
                    });
                    tab.reading.cursor = Some(first);
                    tab.reading.moved = 0;
                }
            }
            KeyCode::End | KeyCode::Char('G') | KeyCode::Esc => tab.reading.follow(),
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(fold) = tab.fold_here()
                    && !tab.unfolded.remove(&fold)
                {
                    tab.unfolded.insert(fold);
                }
            }
            KeyCode::Char('y') => {
                if let Some(item) = tab.current() {
                    return vec![Effect::Copy(crate::text::copy(item))];
                }
            }
            // All of it, every block, as it was given.
            KeyCode::Char('Y') => {
                if let Some(item) = tab.current() {
                    return vec![Effect::Copy(crate::text::source(item))];
                }
            }
            KeyCode::Char('w') => {
                if let Some(item) = tab.current() {
                    return vec![Effect::Save(crate::text::source(item))];
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// What the view laid out last: where each conversation shown is
    /// read from, the moves of the keys settled; the decision it showed
    /// whole; and each patch shown.
    pub fn laid_out(
        &mut self,
        readings: &BTreeMap<SessionId, crate::reading::Reading>,
        boxes: &BTreeMap<SessionId, DecisionBox>,
        painted: &Painted,
        offered: Option<Offered>,
        patches: &BTreeMap<SessionId, crate::changes::PatchLaid>,
        panes_area: Option<ratatui::layout::Rect>,
    ) {
        // A frame too small for panes leaves nothing to click.
        self.panes_area = panes_area;
        self.painted = Some(painted.clone());
        for (session, reading) in readings {
            if let Some(tab) = self.sessions.get_mut(session) {
                tab.reading = reading.clone();
            }
        }
        for (session, laid) in boxes {
            if let Some(tab) = self.sessions.get_mut(session) {
                tab.choosing.view = *laid;
                tab.choosing.moved = false;
            }
        }
        self.offered = offered;
        for (session, changes) in &mut self.changes {
            if let Some(patch) = changes.patch.as_mut() {
                patch.laid = patches.get(session).cloned();
            }
        }
    }

    fn input_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let focus = &mut self.focus;
        let note = &mut self.note;
        let painted = self.painted.as_ref();
        let now = self.now;
        let Leaf::Conversation(id) = self.panes.leaf() else {
            return Vec::new();
        };
        let Some(tab) = self.sessions.get_mut(&id) else {
            return Vec::new();
        };
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            // What waits for its copy is taken back, before it goes.
            KeyCode::Esc if !tab.committing.is_empty() => {
                let (new, again) = tab.take_back_committing();
                *note = Some(format!(
                    "Not sent: {} before it went.",
                    taken_back(new, again)
                ));
            }
            KeyCode::Esc => *focus = Focus::Timeline,
            // A new line: Shift+Enter where the terminal tells it apart,
            // Ctrl+J everywhere.
            KeyCode::Enter if shift => tab.input.insert('\n'),
            KeyCode::Char('j') if ctrl => tab.input.insert('\n'),
            KeyCode::Enter if tab.gone => {
                return vec![Effect::Copy(tab.input.text().to_owned())];
            }
            KeyCode::Enter => {
                if tab.input.text().trim().is_empty() && tab.input.mentions().is_empty() {
                    return Vec::new();
                }
                let made = SubmitId::new().and_then(|submit| {
                    let sent = match tab.running() {
                        Some(turn) if !alt => Sent::Steer(turn),
                        _ => Sent::Prompt(prompt_id()?),
                    };
                    Ok((submit, sent))
                });
                let (id, sent) = match made {
                    Ok(made) => made,
                    Err(why) => {
                        self.note = Some(format!("Nothing was sent: {why}."));
                        return Vec::new();
                    }
                };
                let draft = tab.input.take();
                tab.reading.follow();
                tab.committing.push(Committing {
                    submission: Submission { id, sent, draft },
                    rev: None,
                    since: now,
                    again: false,
                });
                return Vec::new();
            }
            // What may not have arrived: sent again, or taken back.
            // The same, again: a prompt under its own ID, which the worker
            // takes once; a steer only into the turn it steered.
            KeyCode::Char('r') if alt && !tab.uncertain.is_empty() => {
                // Held down, or not what the last frame showed with all it
                // risks: nothing goes.
                let shown = painted
                    .is_none_or(|p| p.uncertain.get(&id) == Some(&(tab.uncertain[0].id, true)));
                if key.kind == KeyEventKind::Repeat || !shown {
                    return Vec::new();
                }
                if let Sent::Steer(turn) = tab.uncertain[0].sent
                    && tab.running() != Some(turn)
                {
                    self.note = Some(
                        "Not sent again: the turn it steered has ended. Alt+X brings its text \
                         back to send anew."
                            .to_owned(),
                    );
                    return Vec::new();
                }
                let first = tab.uncertain.remove(0);
                tab.reading.follow();
                tab.committing.push(Committing {
                    submission: first,
                    rev: None,
                    since: now,
                    again: true,
                });
                return Vec::new();
            }
            KeyCode::Char('x') if alt && !tab.uncertain.is_empty() => {
                let first = tab.uncertain.remove(0);
                tab.input.put_back(first.draft);
                self.note = Some(
                    "Back in the input: sent from there, it is new, and may arrive twice."
                        .to_owned(),
                );
            }
            _ => tab.input.key(key),
        }
        Vec::new()
    }

    fn search_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(search) = &mut self.search else {
            self.close_sheet();
            return Vec::new();
        };
        match key.code {
            KeyCode::Char('q') if ctrl => self.leave(),
            KeyCode::Esc => {
                self.search = None;
                self.close_sheet();
            }
            KeyCode::Up => {
                search.cursor = search.cursor.saturating_sub(1);
                search.note = None;
            }
            KeyCode::Down => {
                search.note = None;
                search.cursor = (search.cursor + 1).min(search.hits().len().saturating_sub(1));
            }
            KeyCode::Enter => {
                // Only hits of the query typed now.
                let Some(hit) = search.hits().get(search.cursor).cloned() else {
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
                    self.asked += 1;
                    let effects = search.ask(self.asked);
                    let query = search.query.text().trim().to_owned();
                    let local = self.local_hits(&query);
                    if let Some(search) = &mut self.search {
                        search.local = local;
                    }
                    return effects;
                }
            }
        }
        Vec::new()
    }

    /// Shows the message `hit` found, in its session's timeline; one no
    /// longer there is said to be gone, and the reader stays where they
    /// were in it.
    fn open_hit(&mut self, hit: &SearchHit) {
        let Some(tab) = self.sessions.get_mut(&hit.session) else {
            if let Some(search) = &mut self.search {
                search.note = Some("That session is no longer on this host.".to_owned());
            }
            return;
        };
        let found = tab
            .view
            .timeline
            .iter()
            .find(|item| matches!(item, TimelineItem::Message(m) if m.id == hit.message))
            .map(TimelineItem::key);
        match found {
            Some(key) => {
                tab.reading.cursor = Some(key);
                tab.reading.reveal = true;
            }
            None => self.trouble_in(
                crate::troubles::Scope::Session(hit.session),
                "The message found is no longer in this session.".to_owned(),
            ),
        }
        self.chosen = true;
        self.search = None;
        self.panes.show(Leaf::Conversation(hit.session));
        self.focus = Focus::Timeline;
    }

    /// The journal was handed revision `rev`: it holds what waits for
    /// its copy and was not yet in one. A revision written already (the
    /// copy unchanged, as when what was uncertain is sent again) sends
    /// what it holds now: no copy of it is coming.
    pub fn covered(&mut self, rev: u64) -> Vec<Effect> {
        let written = self.written;
        let mut effects = Vec::new();
        for tab in self.sessions.values_mut() {
            for c in &mut tab.committing {
                c.rev.get_or_insert(rev);
            }
            effects.extend(tab.send_committed(written, &mut self.note));
        }
        effects.extend(self.starts_covered(rev, written));
        effects
    }

    /// What came of the journal's copy `rev`: written, what it holds goes,
    /// in the order typed; not, a session with anything a copy up to it
    /// first held takes back all it has waiting (what came after stays
    /// after), new text into its input in the order typed, what was sent
    /// again to what may have arrived, said, and nothing of it goes
    /// later. A session only a later copy holds anything of waits for
    /// that copy.
    pub fn journaled(&mut self, rev: u64, written: crate::journal::Written) -> Vec<Effect> {
        let mut effects = self.starts_written(rev, &written);
        let (mut refused, mut uncertain) = (0, 0);
        for tab in self.sessions.values_mut() {
            if written.is_err() {
                if tab
                    .committing
                    .iter()
                    .any(|c| c.rev.is_some_and(|r| r <= rev))
                {
                    let (new, again) = tab.take_back_committing();
                    refused += new;
                    uncertain += again;
                }
                continue;
            }
            effects.extend(tab.send_committed(rev, &mut self.note));
        }
        match written {
            Ok(()) => {
                self.written = self.written.max(rev);
                self.copy_failed = None;
                self.abandoning = false;
            }
            Err(why) => {
                if refused + uncertain > 0 {
                    self.trouble(format!(
                        "not sent, {}: the desk could not keep a copy of it ({why})",
                        taken_back(refused, uncertain)
                    ));
                } else if self.copy_failed.is_none() {
                    self.trouble(format!(
                        "what you typed is not kept, should the desk close: {why}"
                    ));
                }
                self.copy_failed = Some(why);
            }
        }
        effects
    }

    /// What was sent for `session` as `submit` was not taken (`why`): it
    /// goes back into that session's input, before anything typed since,
    /// so nothing typed is lost.
    ///
    /// `unknown`: it went, and no answer came (the worker went, or took
    /// too long), so it may have been taken: kept apart, to be sent again
    /// or taken back; the log may already say.
    pub fn unsent(
        &mut self,
        session: SessionId,
        submission: Submission,
        why: &str,
        unknown: bool,
    ) -> Vec<Effect> {
        let submit = submission.id;
        if let Some(tab) = self.sessions.get_mut(&session).filter(|t| !t.gone) {
            let sent = tab
                .in_flight
                .iter()
                .position(|s| s.id == submit)
                .and_then(|at| tab.in_flight.remove(at));
            let said = match sent {
                Some(sent) if unknown => {
                    tab.again.retain(|id| *id != submit);
                    let again = match sent.sent {
                        Sent::Prompt(_) => "Alt+R sends it again, taken at most once",
                        Sent::Steer(_) => {
                            "Alt+R sends it again into its turn, and if it did arrive the turn \
                             hears it twice"
                        }
                    };
                    tab.uncertain.push(sent);
                    // The log may say already.
                    let settled = tab.settle_sent();
                    let still = tab.uncertain.iter().any(|s| s.id == submit);
                    for text in settled {
                        self.trouble_in(crate::troubles::Scope::Session(session), text);
                    }
                    if !still {
                        return Vec::new();
                    }
                    format!("maybe not sent ({why}): {again}; Alt+X takes it back into the input")
                }
                // Sent again and not taken: as uncertain as it was.
                Some(sent) if tab.again.contains(&submit) => {
                    tab.again.retain(|id| *id != submit);
                    tab.uncertain.insert(0, sent);
                    format!(
                        "not sent again ({why}): it may still have arrived the first time; \
                         Alt+R tries again, Alt+X takes it back into the input"
                    )
                }
                _ => {
                    tab.input.put_back(submission.draft);
                    format!("not sent, back in the input: {why}")
                }
            };
            self.trouble_in(crate::troubles::Scope::Session(session), said);
            return Vec::new();
        }
        // Its session is gone: kept apart with the rest of its text, as it
        // was when it went; let go of since, it stays gone.
        let kept = self
            .orphans
            .iter()
            .any(|(id, typed)| *id == session && typed.sending.iter().any(|s| s.id == submit));
        if kept {
            self.trouble(format!(
                "not sent, and its session is gone: the text is kept apart ({why})"
            ));
        }
        Vec::new()
    }

    /// What was sent for `session` as `submit` was taken.
    pub fn delivered(&mut self, session: SessionId, submit: SubmitId) {
        if let Some(tab) = self.sessions.get_mut(&session)
            && let Some(at) = tab.in_flight.iter().position(|s| s.id == submit)
        {
            tab.in_flight.remove(at);
            tab.again.retain(|id| *id != submit);
            return;
        }
        // A session gone meanwhile: what of it is kept apart arrived.
        if let Some(at) = self.orphans.iter().position(|(id, _)| *id == session) {
            let typed = &mut self.orphans[at].1;
            typed.sending.retain(|s| s.id != submit);
            if typed.draft.text.is_empty() && typed.sending.is_empty() {
                self.orphans.remove(at);
            }
        }
    }

    /// The text kept apart for deleted `session`, made if there is none.
    fn orphan(&mut self, session: SessionId) -> &mut crate::kept::Typed {
        let at = if let Some(at) = self.orphans.iter().position(|(id, _)| *id == session) {
            at
        } else {
            self.orphans.push((session, crate::kept::Typed::default()));
            self.orphans.len() - 1
        };
        &mut self.orphans[at].1
    }

    /// What the desk keeps if it closes now: each session's text, typed
    /// and being sent, and text kept for sessions not yet read.
    #[must_use]
    pub fn kept(&self) -> crate::kept::Kept {
        let mut sessions: Vec<(SessionId, crate::kept::Typed)> = self
            .sessions
            .iter()
            .map(|(id, tab)| {
                (
                    *id,
                    crate::kept::Typed {
                        draft: tab.input.draft(),
                        sending: tab
                            .uncertain
                            .iter()
                            .chain(&tab.in_flight)
                            .chain(tab.committing.iter().map(|c| &c.submission))
                            .cloned()
                            .collect(),
                    },
                )
            })
            .chain(
                self.restoring
                    .iter()
                    .map(|(id, typed)| (*id, typed.clone())),
            )
            .filter(|(_, typed)| !typed.draft.text.is_empty() || !typed.sending.is_empty())
            .collect();
        // A deleted session's text is kept apart.
        sessions.retain(|(id, _)| !self.sessions.get(id).is_some_and(|t| t.gone));
        sessions.sort_by_key(|(id, _)| *id);
        let (draft, starts) = self.kept_lifecycle();
        crate::kept::Kept {
            draft,
            starts,
            sessions,
            orphans: self.kept_apart(),
            layout: Some(crate::kept::Layout {
                panes: self.panes.clone(),
                sidebar: self.sidebar,
                collapsed: self.collapsed.iter().cloned().collect(),
                shells: self.shown_starts(),
                mouse: self.mouse,
            }),
        }
    }

    /// Takes back what the desk kept when it last closed: each session's
    /// text goes into its editor once its log is read.
    pub fn restore(&mut self, kept: crate::kept::Kept) {
        self.restore_lifecycle(kept.draft.as_ref(), kept.starts);
        self.restoring.extend(kept.sessions);
        self.orphans = kept.orphans;
        if !self.orphans.is_empty() {
            self.trouble(orphans_said(self.orphans.len()));
        }
        if let Some(layout) = kept.layout {
            if let Some(panes) = layout.panes.mended() {
                self.panes = panes;
            }
            self.sidebar = layout.sidebar;
            self.collapsed = layout.collapsed.into_iter().collect();
            self.starts = layout.shells.into_iter().collect();
            self.mouse = layout.mouse;
            self.keys_to_pane();
            if self.panes.leaf() == Leaf::Empty {
                self.focus = Focus::Sidebar;
            }
        }
    }

    /// The host read through, with nothing chosen and nothing shown: the
    /// session waiting longest for a decision shows, else the one touched
    /// last. Nothing moves once chosen by hand.
    fn choose_first(&mut self) {
        if self.chosen || self.panes.leaves.values().any(|l| *l != Leaf::Empty) {
            return;
        }
        let first = self.waiting_sessions().first().copied().or_else(|| {
            self.sessions
                .iter()
                .filter(|(_, c)| !c.gone)
                .max_by_key(|(id, c)| (c.touched, **id))
                .map(|(id, _)| *id)
        });
        if let Some(session) = first {
            self.panes.show(Leaf::Conversation(session));
            self.side = Some(Row::Session(session));
            // The keys go to it, to its decision if one waits, unless they
            // are on something else.
            if self.focus == Focus::Sidebar {
                self.focus = Focus::Decision;
                self.focus = self.fitting(Focus::Decision);
            }
        }
    }

    /// Puts what was kept for `session` into its editor.
    fn restore_into(&mut self, session: SessionId) {
        let Some(typed) = self.restoring.remove(&session) else {
            return;
        };
        let Some(tab) = self.sessions.get_mut(&session) else {
            return;
        };
        tab.input.put_back(typed.draft);
        tab.uncertain.extend(typed.sending);
        // What its log holds arrived; the rest may not have.
        let mut said = tab.settle_sent();
        if !tab.uncertain.is_empty() {
            let title = tab.title();
            said.push(format!(
                "“{title}”: {} sent as the desktop closed may not have arrived: Alt+R in its \
                 input sends it again, Alt+X takes it back",
                tab.uncertain.len()
            ));
        }
        for text in said {
            self.trouble_in(crate::troubles::Scope::Session(session), text);
        }
    }

    /// The host has been listed whole: text kept for sessions no longer on
    /// it stays, apart, until let go; a session listed whose log could not
    /// be read keeps its text for when it is.
    fn restored(&mut self, listed: &BTreeSet<SessionId>) {
        let gone: Vec<SessionId> = self
            .restoring
            .keys()
            .filter(|id| !listed.contains(id))
            .copied()
            .collect();
        if gone.is_empty() {
            return;
        }
        for id in gone {
            if let Some(typed) = self.restoring.remove(&id) {
                self.orphans.push((id, typed));
            }
        }
        self.trouble(orphans_said(self.orphans.len()));
    }

    /// All the text kept from deleted sessions, as one.
    /// The text kept from deleted sessions: what was being sent as each
    /// went, and what is typed on a pane of one still shown.
    fn kept_apart(&self) -> Vec<(SessionId, crate::kept::Typed)> {
        let mut apart = self.orphans.clone();
        for (id, tab) in self
            .sessions
            .iter()
            .filter(|(_, t)| t.gone && !t.input.is_empty())
        {
            match apart.iter_mut().find(|(at, _)| at == id) {
                Some((_, typed)) => typed.draft = tab.input.draft(),
                None => apart.push((
                    *id,
                    crate::kept::Typed {
                        draft: tab.input.draft(),
                        sending: Vec::new(),
                    },
                )),
            }
        }
        apart
    }

    #[must_use]
    pub fn orphans_text(&self) -> String {
        self.kept_apart()
            .iter()
            .flat_map(|(_, typed)| typed.sending.iter().map(|s| &s.draft).chain([&typed.draft]))
            .map(|draft| draft.text.as_str())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The text kept from deleted sessions is let go.
    pub(crate) fn forget_orphans(&mut self) {
        self.orphans.clear();
        for tab in self.sessions.values_mut().filter(|t| t.gone) {
            tab.input.take();
        }
        self.prune_gone();
    }

    /// There is text kept from deleted sessions.
    #[must_use]
    pub fn has_orphans(&self) -> bool {
        !self.orphans.is_empty()
            || self
                .sessions
                .values()
                .any(|t| t.gone && !t.input.is_empty())
    }

    /// The answer to search `asked`.
    pub fn found(&mut self, asked: u64, hits: Result<Vec<SearchHit>, String>) {
        let Some(search) = self.search.as_mut().filter(|s| s.asked == asked) else {
            return;
        };
        search.answered = asked;
        match hits {
            Ok(hits) => {
                search.indexed = hits;
                search.unavailable = None;
            }
            Err(why) => {
                search.indexed.clear();
                search.unavailable = Some(why);
            }
        }
        search.cursor = search.cursor.min(search.hits().len().saturating_sub(1));
    }

    /// The messages of this desk's sessions that hold `query`: the most
    /// recently touched sessions first, each newest first.
    fn local_hits(&self, query: &str) -> Vec<SearchHit> {
        if query.is_empty() {
            return Vec::new();
        }
        let mut sessions: Vec<&Conversation> = self.sessions.values().collect();
        sessions.sort_by_key(|tab| std::cmp::Reverse(tab.touched));
        sessions
            .into_iter()
            .flat_map(|tab| {
                tab.view.timeline.iter().rev().filter_map(move |item| {
                    let TimelineItem::Message(message) = item else {
                        return None;
                    };
                    let text = crate::text::searched(message);
                    crate::text::find_folded(&text, query, 0)?;
                    Some(SearchHit {
                        session: tab.origin.session,
                        message: message.id.clone(),
                        snippet: text,
                    })
                })
            })
            .take(SEARCH_LIMIT as usize)
            .collect()
    }

    fn modes(&self) -> core_schema::term::TermModes {
        self.focused_term()
            .and_then(|term| self.screens.get(&term))
            .and_then(|s| s.screen.as_ref())
            .map_or(
                core_schema::term::TermModes {
                    bits: 0,
                    kitty_keyboard: 0,
                },
                |screen| screen.modes,
            )
    }

    pub(crate) fn shell_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(term) = self.focused_term().filter(|_| self.shell_ready()) else {
            // One attached that printed nothing is used as it is, asked.
            if let Some((term, shell)) = self
                .focused_term()
                .and_then(|t| Some((t, self.screens.get(&t)?)))
                .filter(|(_, s)| s.silent && !s.drawn && s.ended.is_none() && s.again.is_none())
                .filter(|_| key.code == KeyCode::Enter && key.kind == KeyEventKind::Press)
            {
                return vec![Effect::UseAnyway {
                    term,
                    attach: shell.attach,
                }];
            }
            self.note = Some(self.not_ready());
            return Vec::new();
        };
        let Some((typed, mods)) = terminal_key(key) else {
            return Vec::new();
        };
        let attach = self.screens.get(&term).map(|s| s.attach);
        if self.releases {
            let code = held_code(key.code);
            match (key.kind, attach) {
                (KeyEventKind::Press, Some(attach)) => {
                    self.held.insert(code, Held::To { term, attach, key });
                }
                // A repeat goes only where its press went: not of a key
                // pressed elsewhere, or into the desk.
                (KeyEventKind::Repeat, _) => {
                    let ours = matches!(
                        self.held.get(&code),
                        Some(Held::To { term: t, attach: a, .. }) if *t == term && Some(*a) == attach
                    );
                    if !ours {
                        return Vec::new();
                    }
                }
                _ => {}
            }
        }
        let bytes = if key.kind == KeyEventKind::Repeat {
            keys::repeat(&typed, mods, self.modes())
        } else {
            keys::encode(typed, mods, self.modes())
        };
        vec![Effect::ShellInput { term, bytes }]
    }

    /// A key let go: said to the attachment that heard its press, if its
    /// program asked to hear releases; a press the desk took has none.
    fn released(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(Held::To { term, attach, .. }) = self.held.remove(&held_code(key.code)) else {
            return Vec::new();
        };
        let Some((now, screen)) = self.screen_of(term) else {
            return Vec::new();
        };
        let Some((typed, mods)) = terminal_key(key).filter(|_| now == attach) else {
            return Vec::new();
        };
        let bytes = keys::release(&typed, mods, screen.modes);
        if bytes.is_empty() {
            return Vec::new();
        }
        vec![Effect::ShellRelease {
            term,
            attach,
            bytes,
        }]
    }

    /// A fresh press is whoever takes it now.
    fn pressed_as(&mut self, key: KeyEvent, held: Held) {
        if self.releases && key.kind == KeyEventKind::Press {
            self.held.insert(held_code(key.code), held);
        }
    }

    /// Whether a repeat goes on to be routed: only to who took its press,
    /// and only while it would take it again. A press goes on always.
    fn owns_repeat(&self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Repeat {
            return true;
        }
        match self.held.get(&held_code(key.code)) {
            // The program checks it is its attachment's.
            Some(Held::To { term, .. }) => {
                !self.prefixed
                    && (self.sending
                        || (self.focus == Focus::Shell && self.focused_term() == Some(*term)))
            }
            Some(Held::Desk { focus, pane, moves }) => {
                !self.prefixed
                    && !self.sending
                    && *focus == self.focus
                    && *pane == self.panes.focused()
                    && *moves == self.moves
            }
            Some(Held::LetGo | Held::Swallowed) | None => false,
        }
    }

    /// Keys held by a program that no longer has the keys (another pane,
    /// a sheet, another attachment, its pane closed, the window left) are
    /// let go there, told as the release it would have heard; their
    /// repeats and release then go nowhere.
    fn let_go(&mut self) {
        if !self.releases {
            return;
        }
        // The window left: the outer terminal says no release from now on.
        let owner = self
            .focused_term()
            .filter(|_| self.window_focused && self.shell_ready())
            .and_then(|term| Some((term, self.screens.get(&term)?.attach)));
        self.let_go_but(owner);
    }

    /// The desk closes: every key a program holds is let go there, told
    /// as the release it would have heard, in the outbox; then nothing
    /// more is pressed.
    pub fn closing(&mut self) {
        if self.releases {
            self.let_go_but(None);
        }
    }

    /// Keys held by any program but `owner` are let go.
    fn let_go_but(&mut self, owner: Option<(TermId, u64)>) {
        let lost: Vec<(KeyCode, TermId, u64, KeyEvent)> = self
            .held
            .iter()
            .filter_map(|(code, held)| match *held {
                Held::To { term, attach, key } if owner != Some((term, attach)) => {
                    Some((*code, term, attach, key))
                }
                _ => None,
            })
            .collect();
        for (code, term, attach, key) in lost {
            self.held.insert(code, Held::LetGo);
            let Some((_, screen)) = self.screen_of(term).filter(|(now, _)| *now == attach) else {
                continue;
            };
            let Some((typed, mods)) = terminal_key(KeyEvent {
                kind: KeyEventKind::Release,
                ..key
            }) else {
                continue;
            };
            let bytes = keys::release(&typed, mods, screen.modes);
            if !bytes.is_empty() {
                self.outbox.push(Effect::ShellRelease {
                    term,
                    attach,
                    bytes,
                });
            }
        }
    }

    /// What the desk did of itself, for the loop to carry out.
    pub fn take_outbox(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.outbox)
    }

    /// Why the focused terminal takes no keys now: nothing typed is kept
    /// for later, so it is said.
    fn not_ready(&self) -> String {
        let shell = self.focused_term().and_then(|t| self.screens.get(&t));
        match shell {
            Some(s) if s.again.is_some() => "Watching it again: nothing typed was sent.",
            Some(s) if s.ended.is_some() => "It has ended: nothing typed was sent.",
            Some(s) if s.silent && !s.drawn => {
                "It has printed nothing yet: nothing typed was sent. Enter uses it as it is."
            }
            _ => "Attaching: nothing typed was sent until its screen shows.",
        }
        .to_owned()
    }

    #[must_use]
    pub fn shell_ready(&self) -> bool {
        self.focus == Focus::Shell
            && self.focused_term().is_some_and(|term| {
                self.screens
                    .get(&term)
                    .is_some_and(|s| s.drawn && s.ended.is_none() && s.again.is_none())
                    && self.term_painted(term)
            })
    }

    /// `term`'s screen, as attached now, was painted by the last frame.
    pub(crate) fn term_painted(&self, term: TermId) -> bool {
        let attach = self.screens.get(&term).map(|s| s.attach);
        self.painted
            .as_ref()
            .is_none_or(|p| attach.is_some() && p.terms.get(&term).copied() == attach)
    }

    /// `session`'s editor was painted by the last frame.
    fn editor_painted(&self, session: SessionId) -> bool {
        self.painted
            .as_ref()
            .is_none_or(|p| p.editors.contains(&session))
    }

    /// Whether `info` is shown: another data directory's terminals never
    /// are, here or anywhere.
    fn shown_here(&self, info: &TermInfo) -> bool {
        core_ports::labels::scope(&self.root.to_string_lossy(), &info.labels)
            != core_ports::labels::Scope::Other
    }

    pub fn terms_news(&mut self, news: News) -> Vec<Effect> {
        match news {
            News::Listed(mut all) => {
                all.retain(|t| self.shown_here(t));
                all.sort_by_key(|t| t.id);
                self.terms = all;
                self.terms_listed = true;
                self.check_starts();
                self.terms_unavailable = None;
                self.recovered(crate::troubles::Scope::Terminals);
            }
            News::Changed(info) => {
                match self.terms.binary_search_by_key(&info.id, |t| t.id) {
                    Ok(at) if self.shown_here(&info) => self.terms[at] = info,
                    Ok(at) => {
                        self.terms.remove(at);
                    }
                    Err(at) if self.shown_here(&info) => self.terms.insert(at, info),
                    Err(_) => {}
                }
                self.check_starts();
            }
            News::Removed(id) => self.terms.retain(|t| t.id != id),
            News::Unavailable(why) => self.terms_unavailable = Some(why),
            News::Started(info) => {
                let term = info.id;
                if let Err(at) = self.terms.binary_search_by_key(&term, |t| t.id) {
                    self.terms.insert(at, info);
                }
                // It goes to the pane it was asked for, if that still waits
                // for it; it takes the keys only if they are on that pane,
                // so it never takes the keys of what is looked at now.
                if let Some(pane) = self.starting.take()
                    && self.panes.leaves.get(&pane) == Some(&Leaf::Empty)
                {
                    self.panes.leaves.insert(pane, Leaf::Terminal(term));
                    if self.panes.focused() == pane && self.focus == Focus::Blank {
                        self.focus = Focus::Shell;
                    }
                }
            }
            News::Failed(why) => {
                self.starting = None;
                self.trouble_in(crate::troubles::Scope::Terminals, why);
            }
            News::Dropped { why, .. } => self.trouble_in(crate::troubles::Scope::Terminals, why),
            News::Ended { term, attach, end } => self.ended(term, attach, end),
        }
        self.settle();
        Vec::new()
    }

    /// An attachment ended: an exit or a failure is said, the last screen
    /// kept; lost, a terminal listed as running is watched again.
    fn ended(&mut self, term: TermId, attach: u64, end: crate::shells::Ended) {
        use crate::shells::Ended;
        let running = self.terms.iter().any(|t| t.id == term && Self::is_live(t));
        let Some(shell) = self.screens.get_mut(&term).filter(|s| s.attach == attach) else {
            return;
        };
        match end {
            Ended::Exited(exit) => shell.ended = Some(exit.describe()),
            Ended::Lost(why) if running => {
                // A screen drawn since the last loss starts the count again.
                shell.losses = if shell.drawn { 0 } else { shell.losses + 1 };
                shell.ended = Some(format!("{why}: watching it again…"));
                shell.again = Some(UnixMillis(
                    self.now.0 + Shell::again_after(term, shell.losses),
                ));
            }
            // Gone from the list, or not to be watched: said, not tried.
            Ended::Lost(why) | Ended::Failed(why) => shell.ended = Some(why),
        }
    }

    /// Takes `term`'s screen as drawn through `attach`; whether it is
    /// this attachment's, and so taken.
    /// `term`, through `attach`, has printed nothing a while after it was
    /// sized.
    pub fn silent(&mut self, term: TermId, attach: u64) {
        if let Some(shell) = self.screens.get_mut(&term).filter(|s| s.attach == attach) {
            shell.silent = true;
        }
    }

    pub fn screen(&mut self, term: TermId, attach: u64, screen: TermSnapshot) -> bool {
        let Some(shell) = self.screens.get_mut(&term).filter(|s| s.attach == attach) else {
            return false;
        };
        if let Some(copying) = self.copying.as_mut().filter(|c| c.term == term) {
            copying.live(&screen);
        }
        shell.screen = Some(screen);
        shell.drawn = true;
        true
    }

    /// Its images said by name: they show in the focused terminal only.
    /// The screens whose images show: each drawn in a shown pane through
    /// its attachment, the focused terminal's first.
    #[must_use]
    pub fn image_screens(
        &self,
        panes: Option<ratatui::layout::Rect>,
    ) -> Vec<crate::outer::OnScreen<'_>> {
        let focused = self.focused_term();
        let arranged = self.arranged_terms(panes);
        let mut shells: Vec<&Shell> = self
            .screens
            .values()
            .filter(|s| arranged.contains(&s.term) && s.drawn && s.screen.is_some())
            .collect();
        shells.sort_by_key(|s| Some(s.term) != focused);
        shells
            .into_iter()
            .filter_map(|s| {
                let screen = s.screen.as_ref()?;
                Some(crate::outer::OnScreen {
                    term: s.term,
                    attach: s.attach,
                    images: &screen.images,
                    cell_px: screen.cell_px,
                })
            })
            .collect()
    }

    /// The terminals the panes show now: those whose panes the last frame
    /// painted, copy mode included (none under a sheet, nor one a zoom or
    /// a crowded split hides); before any frame, those of the panes shown.
    fn drawn_terms(&self) -> BTreeSet<TermId> {
        if let Some(painted) = &self.painted {
            return painted.shown.clone();
        }
        if self.focus.is_sheet() {
            return BTreeSet::new();
        }
        self.panes
            .visible()
            .into_iter()
            .filter_map(|(_, leaf)| match leaf {
                Leaf::Terminal(term) => Some(term),
                _ => None,
            })
            .collect()
    }

    /// The terminals whose program's screen the next frame paints, the
    /// panes laid out in `panes` (as [`crate::view::panes_area`] has it):
    /// one too crowded to show, under a sheet, or in copy mode, is not.
    #[must_use]
    pub fn arranged_terms(&self, panes: Option<ratatui::layout::Rect>) -> BTreeSet<TermId> {
        let Some(area) = panes.filter(|_| !self.focus.is_sheet()) else {
            return BTreeSet::new();
        };
        let copied = self.copying.as_ref().map(|c| c.term);
        crate::view::arrange(&self.panes, area)
            .rects
            .into_iter()
            .filter_map(|(pane, _)| match self.panes.leaves.get(&pane) {
                Some(Leaf::Terminal(term)) if Some(*term) != copied => Some(*term),
                _ => None,
            })
            .collect()
    }

    /// The images planned for each screen in `planned`; every other
    /// screen's go, as none of them is drawn with its own.
    pub fn images_planned(&mut self, planned: Vec<(TermId, Vec<crate::outer::ImageCells>)>) {
        let mut planned: BTreeMap<TermId, Vec<crate::outer::ImageCells>> =
            planned.into_iter().collect();
        for (term, shell) in &mut self.screens {
            shell.images = planned.remove(term).unwrap_or_default();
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
    /// The hits of the query typed now: the index's, ranked, then what
    /// only this desk has (newer than the index, or with no index at
    /// all); while the index has not answered, the desk's own.
    #[must_use]
    pub fn hits(&self) -> Vec<SearchHit> {
        if self.answered != self.asked {
            return self.local.clone();
        }
        let mut hits = self.indexed.clone();
        for hit in &self.local {
            if !hits
                .iter()
                .any(|h| h.session == hit.session && h.message == hit.message)
            {
                hits.push(hit.clone());
            }
        }
        hits.truncate(SEARCH_LIMIT as usize);
        hits
    }

    /// The index has still to answer the query typed now.
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.answered != self.asked
    }

    /// A new search, `asked`, for the query as it is now.
    fn ask(&mut self, asked: u64) -> Vec<Effect> {
        self.asked = asked;
        self.cursor = 0;
        self.note = None;
        let query = self.query.text().trim().to_owned();
        if query.is_empty() {
            self.indexed.clear();
            self.local.clear();
            self.unavailable = None;
            self.answered = asked;
            return Vec::new();
        }
        vec![Effect::Search {
            asked: self.asked,
            query,
        }]
    }
}

impl Desk {
    /// Copy mode on the focused terminal's screen as it shows now; with
    /// `page_up`, a page up at once.
    pub(crate) fn enter_copy(&mut self, page_up: bool) -> Vec<Effect> {
        let Some(term) = self.focused_term() else {
            return Vec::new();
        };
        let Some((attach, screen)) = self.screen_of(term) else {
            self.note = Some("Nothing shows in it yet to copy from.".to_owned());
            return Vec::new();
        };
        let mut copying = crate::copying::Copying::new(term, attach, screen.clone());
        if page_up {
            copying.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        }
        self.copying = Some(copying);
        self.focus = Focus::Copy;
        self.copy_rows()
    }

    fn copy_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(copying) = self.copying.as_mut() else {
            self.keys_to_pane();
            return Vec::new();
        };
        match copying.key(key) {
            crate::copying::Step::Leave => {
                self.copying = None;
                self.keys_to_pane();
                Vec::new()
            }
            crate::copying::Step::Unknown => {
                self.note = Some("In copy mode: q or Escape goes back to the terminal.".to_owned());
                Vec::new()
            }
            crate::copying::Step::Open(uri) => {
                self.note = Some(format!("Opening {uri}"));
                vec![Effect::OpenLink(uri)]
            }
            crate::copying::Step::Export => {
                let (term, attach) = (copying.term, copying.attach);
                let exporting = copying.export();
                self.exporting(term, attach, exporting)
            }
            crate::copying::Step::Said(why) => {
                self.note = Some(why.to_owned());
                self.copy_rows()
            }
            crate::copying::Step::Copy { text, leave } => {
                // Said while still in copy mode; refused, the selection
                // stays, and so does copy mode.
                let effects = self.copying(vec![Effect::Copy(text)]);
                if leave && !effects.is_empty() {
                    self.copying = None;
                    self.keys_to_pane();
                }
                effects
            }
            crate::copying::Step::Moved => self.copy_rows(),
        }
    }

    /// The history copy mode needs next, if any.
    pub(crate) fn copy_rows(&mut self) -> Vec<Effect> {
        let Some(copying) = self.copying.as_mut() else {
            return Vec::new();
        };
        let (term, attach) = (copying.term, copying.attach);
        let mut effects: Vec<Effect> = copying
            .wants()
            .map(|(generation, from, count)| Effect::TermRows {
                term,
                attach,
                generation,
                from,
                count,
            })
            .into_iter()
            .collect();
        if let Some(find) = copying.finding() {
            effects.push(Effect::TermFind { term, attach, find });
        }
        if let Some(told) = copying.told.take() {
            self.note = Some(told);
        }
        effects
    }

    /// What `term`'s engine found for copy mode's search `ticket`.
    pub fn term_found(
        &mut self,
        term: TermId,
        attach: u64,
        ticket: u64,
        found: Result<Option<crate::finding::Hit>, core_schema::term::RowsRefused>,
    ) -> Vec<Effect> {
        let Some(copying) = self
            .copying
            .as_mut()
            .filter(|c| c.term == term && c.attach == attach)
        else {
            return Vec::new();
        };
        copying.found(ticket, found);
        self.copy_rows()
    }

    /// History rows read for copy mode, or why not.
    pub fn rows_read(
        &mut self,
        term: TermId,
        attach: u64,
        read: Result<core_schema::term::TermRows, core_schema::term::RowsRefused>,
    ) -> Vec<Effect> {
        let Some(copying) = self
            .copying
            .as_mut()
            .filter(|c| c.term == term && c.attach == attach)
        else {
            return Vec::new();
        };
        copying.took(read);
        self.copy_rows()
    }
}

impl Desk {
    /// Saves the focused terminal's text (all it keeps) and opens it in
    /// the user's editor beside it.
    pub(crate) fn export_focused(&mut self) -> Vec<Effect> {
        let Some(term) = self.focused_term() else {
            return Vec::new();
        };
        let Some((attach, screen)) = self.screen_of(term) else {
            self.note = Some("Nothing shows in it yet to save.".to_owned());
            return Vec::new();
        };
        let exporting = crate::copying::Copying::new(term, attach, screen.clone()).export();
        self.exporting(term, attach, exporting)
    }

    fn exporting(
        &mut self,
        term: TermId,
        attach: u64,
        exporting: crate::copying::Exporting,
    ) -> Vec<Effect> {
        self.exports_asked += 1;
        let job = self.exports_asked;
        if let Some((_, pane)) = self.panes.find(Leaf::Terminal(term)) {
            self.exports.insert(job, ExportFrom { pane, term, attach });
        }
        match exporting {
            crate::copying::Exporting::Text(text) => vec![Effect::Export { job, text }],
            crate::copying::Exporting::Read(export) => {
                self.note = Some("Reading what the terminal keeps…".to_owned());
                vec![Effect::TermExport {
                    job,
                    term,
                    attach,
                    export,
                }]
            }
            crate::copying::Exporting::Refused(why) => {
                self.exports.remove(&job);
                self.note = Some(why.to_owned());
                Vec::new()
            }
        }
    }

    /// Everything a terminal keeps as text, read to save; or why not.
    pub fn term_exported(
        &mut self,
        job: u64,
        saved: Result<(String, bool), String>,
    ) -> Vec<Effect> {
        match saved {
            Ok((path, dropped)) => {
                let effects = self.exported(job, Ok(path));
                if dropped {
                    self.trouble(
                        "older lines went while the terminal was read: the rest is saved"
                            .to_owned(),
                    );
                }
                effects
            }
            Err(why) => {
                self.exports.remove(&job);
                self.trouble(format!("could not save the terminal's text: {why}"));
                Vec::new()
            }
        }
    }

    /// Where a terminal's text was saved: opened in the user's editor
    /// beside, or said.
    pub fn exported(&mut self, job: u64, saved: Result<String, String>) -> Vec<Effect> {
        let from = self.exports.remove(&job);
        let path = match saved {
            Ok(path) => path,
            Err(why) => {
                self.trouble(format!("could not save: {why}"));
                return Vec::new();
            }
        };
        let Some(mut argv) = self.editor.clone() else {
            self.said_saved(&path, "; set $VISUAL or $EDITOR to open it here.");
            return Vec::new();
        };
        if self.starting.is_some() || self.terms_unavailable.is_some() {
            self.said_saved(&path, ".");
            return Vec::new();
        }
        // Beside the pane it came from, if that still shows the same
        // terminal, as it was attached, in this tab, and is drawn now: not
        // under a sheet, nor hidden by another zoomed or a crowded split.
        // Else the desk stays as it is, and where it went is said.
        let beside = from.filter(|from| {
            self.panes.find(Leaf::Terminal(from.term)) == Some((self.panes.active, from.pane))
                && self.screens.get(&from.term).map(|s| s.attach) == Some(from.attach)
                && self.drawn_terms().contains(&from.term)
        });
        let Some(from) = beside else {
            self.said_saved(&path, ".");
            return Vec::new();
        };
        self.panes.focus(from.pane);
        self.said_saved(&path, &format!("; opening it in {}.", argv[0]));
        argv.push(path);
        self.shell_beside(argv)
    }
}

impl Desk {
    /// The terminal that has the focus, through its attachment: the
    /// window focused, the keys on its pane (no sheet, not copy mode), its
    /// screen drawn and running.
    fn focus_holder(&self) -> Option<(TermId, u64)> {
        if !self.window_focused || self.focus != Focus::Shell {
            return None;
        }
        let term = self.focused_term()?;
        let shell = self.screens.get(&term)?;
        (shell.drawn && shell.ended.is_none() && shell.again.is_none())
            .then_some((term, shell.attach))
    }

    /// Focus reports (1004) owed: out to the terminal that had the focus,
    /// in to the one that has it, each only if its program asked.
    pub fn focus_reports(&mut self) -> Vec<Effect> {
        let holder = self.focus_holder();
        if holder == self.focus_told {
            return Vec::new();
        }
        let told = std::mem::replace(&mut self.focus_told, holder);
        let asked = |desk: &Self, (term, attach): (TermId, u64)| {
            desk.screen_of(term).is_some_and(|(now, screen)| {
                now == attach && screen.modes.bits & core_schema::term::TermModes::FOCUS_EVENTS != 0
            }) && desk
                .screens
                .get(&term)
                .is_some_and(|s| s.drawn && s.ended.is_none() && s.again.is_none())
        };
        let mut effects = Vec::new();
        for (to, bytes) in [(told, b"\x1b[O"), (holder, b"\x1b[I")] {
            if let Some(to) = to.filter(|t| asked(self, *t)) {
                effects.push(Effect::ShellInput {
                    term: to.0,
                    bytes: bytes.to_vec(),
                });
            }
        }
        effects
    }
}

/// A key as its press and release are paired: a letter in either case is
/// one key, Shift held or let go first.
/// Where a terminal's text being saved came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExportFrom {
    pane: PaneId,
    term: TermId,
    attach: u64,
}

/// A key held down, as far as programs are concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    /// Pressed into `term` through `attach`.
    To {
        term: TermId,
        attach: u64,
        key: KeyEvent,
    },
    /// Its program lost the keys and was told it was let go: its repeats
    /// and release go nowhere, until it is pressed again.
    LetGo,
    /// Taken by the desk with `focus` there, in `pane`, after `moves` by
    /// hand: its repeats go to the desk while the keys stay in that part
    /// of that pane, not moved since (away and back is a move: what it
    /// typed into went).
    Desk {
        focus: Focus,
        pane: PaneId,
        moves: u64,
    },
    /// Taken as the prefix or the command after it: its repeats go
    /// nowhere.
    Swallowed,
}

fn held_code(code: KeyCode) -> KeyCode {
    match code {
        KeyCode::Char(c) => KeyCode::Char(c.to_lowercase().next().unwrap_or(c)),
        KeyCode::BackTab => KeyCode::Tab,
        other => other,
    }
}

impl Desk {
    /// The cursor's shape and blink the focused program asked for, while
    /// its screen is shown with the keys (no sheet, not copy mode); else
    /// none, the outer terminal's own.
    #[must_use]
    pub fn cursor_style(&self) -> Option<(core_schema::term::CursorShape, bool)> {
        if !self.shell_ready() {
            return None;
        }
        let (_, screen) = self.screen_of(self.focused_term()?)?;
        Some((screen.cursor.shape, screen.cursor.blinking))
    }
}

/// A new prompt's ID, random so no two desks give the same.
fn prompt_id() -> Result<PromptId, String> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|e| format!("no prompt ID could be made ({e})"))?;
    Ok(PromptId(id))
}

/// What is said of text kept from `n` deleted sessions.
fn orphans_said(n: usize) -> String {
    let sessions = if n == 1 { "a session" } else { "sessions" };
    format!(
        "text kept for {sessions} deleted since is kept apart: the commands (Ctrl+B ?) copy it \
         or let it go"
    )
}
