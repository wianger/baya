//! Ch0, the control channel (design §4, §6), carrying [`Control`] frames
//! both ways. A host's first frame on it is always
//! [`Notice::Welcome`].
//!
//! - Between a host and its clients: the host's sessions as they change
//!   (the Inbox), what a client asks of them (prompts, steering, new
//!   sessions, search), approvals and their cancellation, resolutions,
//!   the hosts the client can reach and the path to it, and the remote
//!   desktop's virtual screen and pairing.
//! - Between two hosts: session collaboration (§6) on behalf of an agent,
//!   the probes of the edge-chasing deadlock detection, and each host's
//!   repository aliases.
//!
//! A [`Request`] is answered by exactly one [`Reply`] with its ID; a
//! [`Notice`] is never answered.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::collab::{FileChange, Liveness, SessionRef, SessionRequest, SpawnBudget, Workspace};
use crate::event::{ApprovalContext, Decision};
use crate::ids::{
    DeviceId, FenceEpoch, MessageId, PromptId, RequestId, RunId, Seq, SessionId, TermId, TurnId,
    UnixMillis,
};
use crate::prompt::Part;
use crate::run::{NewRun, Run, RunMember, RunSummary};
use crate::term::TermSize;
use crate::worker::{ConfigValue, CoordOutcome};

/// Most bytes of a part of a listing told in parts ([`Notice::Sessions`],
/// [`Notice::Runs`]), unless one item is more.
pub const PAGE_BYTES: usize = 1 << 20;

/// Most hops a probe travels before it is taken for "no cycle", the first
/// time; a wait probed again goes twice as far each time, up to
/// `u8::MAX`.
pub const PROBE_HOPS: u8 = 16;

/// One Ch0 frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Control {
    Request { id: u32, body: Request },
    Reply { id: u32, body: Reply },
    Notice(Notice),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request {
    /// A client decides an approval of one of the host's sessions.
    Resolve {
        session: SessionId,
        request_id: RequestId,
        fence_epoch: FenceEpoch,
        decision: Decision,
    },
    /// A client drives one of the host's live sessions; answered with
    /// [`Reply::Turn`] for a prompt or a steer, [`Reply::Done`] for the
    /// rest, or a refusal.
    Command {
        session: SessionId,
        command: SessionCommand,
    },
    /// A client starts a session; answered with [`Reply::Created`].
    Create(NewSession),
    /// A client starts the worker of a dead session again; answered with
    /// [`Reply::Done`] once it is live.
    Resume { session: SessionId },
    /// A client names a session (`None` takes its name back, and the
    /// agent's shows): its worker writes it if it runs, a one-shot one if
    /// not. Answered with [`Reply::Done`] once it is in the session's log.
    Rename {
        session: SessionId,
        title: Option<String>,
    },
    /// A client asks for a session's companion shell: the one it has, or a
    /// new one in its folder at `size` (resized when first watched if
    /// `None`). Answered with [`Reply::Shell`].
    OpenShell {
        session: SessionId,
        size: Option<TermSize>,
    },
    /// A client deletes a session that is not live: its log, its blobs'
    /// references and, for a snapshot, its directory. A worktree is the
    /// user's and stays. Its companion shells tagged in `stop_shells` (the
    /// tags the user was shown) are stopped; any other is kept as the
    /// user's own, belonging to no session. Asked again for a session
    /// already gone, it is answered as [`Request::LookUpShellCleanup`] is,
    /// nothing tried again, and refused if it names shells to stop that its
    /// delete did not. Answered with [`Reply::Deleted`].
    Delete {
        session: SessionId,
        stop_shells: Vec<String>,
    },
    /// What came of a deleted session's companion shells, as it stands:
    /// nothing is tried. Still [`CleanupPhase::InProgress`], the client is
    /// told how it ends with [`Notice::ShellCleanup`]. Refused as
    /// [`Refused::SessionLive`] for a session not deleted, and as
    /// [`Refused::NoSuchSession`] for one whose deletion the host does not
    /// know. Answered with [`Reply::Deleted`].
    LookUpShellCleanup { session: SessionId },
    /// The person asks for a deleted session's companion shells to be seen
    /// to again, with the shells to stop its delete named: once given up
    /// on ([`CleanupPhase::Exhausted`]), the host tries again for a while.
    /// Answered with [`Reply::Deleted`] as the try ends.
    RetryShellCleanup { session: SessionId },
    /// A client searches the text of every session of the host.
    Search { query: String, limit: u32 },
    /// A client lists the sessions an agent of the host keeps itself, to
    /// import one (`only`: those of one directory); answered with
    /// [`Reply::Importable`].
    Importable { agent: String, only: Option<String> },
    /// A client makes a session of one its agent keeps, with its history:
    /// where it works and what it is called are the agent's own listing's
    /// on the host (`only`: as it lists one directory's, for a session
    /// past what a whole listing holds). Answered with [`Reply::Created`]
    /// once it is live, or at once with the session it already is.
    Import {
        agent: String,
        agent_session: String,
        only: Option<String>,
    },
    /// What the session changed in its workspace since its base: its files
    /// as they are now, a page of them; with `more_of`, the next page of
    /// a listing already begun, at the state it was taken at. Answered with
    /// [`Reply::Changes`]; a file's patch comes on Bulk.
    Changes {
        session: SessionId,
        more_of: Option<ChangesFrom>,
    },
    /// Lands a stopped worktree session's work: what its workspace holds,
    /// which must still be the state `at` its changes were listed at,
    /// committed with `message` on its own branch; with `integrate`,
    /// brought into the branch it came from without touching any
    /// checkout. Answered with [`Reply::Landed`]; only work brought in
    /// closes the session.
    /// A companion shell running in the worktree, which closing removes,
    /// refuses it with [`Refused::ShellsOpen`] unless its tag is in
    /// `stop_shells`: those are stopped first.
    Land {
        session: SessionId,
        at: String,
        message: String,
        integrate: bool,
        stop_shells: Vec<String>,
    },
    /// Throws a stopped worktree session's worktree and branch away and
    /// closes it. Without `accept` nothing is done: answered with
    /// [`Reply::AtRisk`], what it would lose now. With the token that gave,
    /// done while the worktree still holds just that ([`Reply::Discarded`]),
    /// refused with [`Refused::WorkspaceChanged`] once it does not.
    /// Its shells as for [`Request::Land`].
    Discard {
        session: SessionId,
        accept: Option<String>,
        stop_shells: Vec<String>,
    },
    /// A client gives one prompt to several agents at once, each in a new
    /// worktree of the same repository from the same commit. Answered with
    /// [`Reply::Run`] once the run is kept, before any member starts;
    /// [`Notice::Run`] follows each member. Asking again with the same
    /// run answers the same; with other parameters, it is refused.
    CreateRun(NewRun),
    /// No more of the run's members start; those started go on as
    /// sessions. Answered with [`Reply::Run`].
    CancelRun { run: RunId },
    /// The host forgets a run none of whose members has a session (every
    /// one failed before its session began). A run is forgotten by itself
    /// once its last member's session is deleted. Answered with
    /// [`Reply::Done`].
    ForgetRun { run: RunId },
    /// The run's members compared as they are now. Answered with
    /// [`Reply::RunSummary`].
    RunSummary { run: RunId },
    /// The session's files and folders that best match `query` (fuzzy,
    /// as a picker types it), at most `limit` (at most [`MOST_FILES`]).
    /// Answered with [`Reply::Files`].
    Files {
        session: SessionId,
        query: String,
        limit: u16,
    },
    /// A host carries out a session primitive for an agent on another
    /// host: `caller` asked, within the tree `budget.root` names. `asked`
    /// is the asking host's number for it, never reused while it runs:
    /// how a [`Notice::Withdraw`] names it.
    Session {
        caller: SessionRef,
        budget: SpawnBudget,
        request: SessionRequest,
        asked: u64,
    },
    /// A host follows a wait edge into this host (design §6).
    Probe(Probe),
    /// A client wants the host's desktop (design §8): its main screen, as
    /// it is, while the client holds it. Answered with [`Reply::Screen`].
    ScreenStart,
    /// The client asked the host's streamer to pair with this PIN, which
    /// it made up, naming that pairing by the random `attempt`: the host
    /// enters it there, while `hold` is the screen's. Answered with
    /// [`Reply::Done`] once the streamer keeps this pairing and no other
    /// of the client's device.
    ScreenPair {
        hold: u64,
        pin: String,
        attempt: u64,
    },
    /// The client is done with the screen it holds by `hold`: the stream
    /// ends, unless a later start holds it now; also when its link drops.
    /// Answered with [`Reply::Done`].
    ScreenStop { hold: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Reply {
    /// The decision took effect.
    Resolved,
    /// The approval was decided already, or its fence epoch has passed.
    Stale,
    /// What the session primitive came to.
    Session(CoordOutcome),
    Probed(Probed),
    /// The prompt or steer of a [`Request::Command`] runs as `turn`, or,
    /// `queued`, waits to.
    Turn {
        turn: TurnId,
        queued: bool,
    },
    /// The session [`Request::Create`] started, live, its prompt sent.
    Created {
        session: SessionId,
    },
    Done,
    Hits(Vec<SearchHit>),
    /// What a [`Request::Importable`] found: every session the agent
    /// listed unless `complete` is false (then too many to take at once:
    /// one directory's are fewer).
    Importable {
        sessions: Vec<Importable>,
        complete: bool,
    },
    /// The host's streamer serves its screen, `width` by `height` pixels,
    /// at this HTTP port of the host's network addresses.
    Screen {
        port: u16,
        width: u16,
        height: u16,
        /// This start's hold on the screen, which pairing and stopping
        /// name: a stop meant for an earlier start never ends a later one.
        hold: u64,
    },
    Changes(ChangesPage),
    Landed(Landed),
    AtRisk(AtRisk),
    /// The session is deleted; what came of its companion shells.
    Deleted(ShellCleanup),
    /// The worktree is gone and the session closed; in jj, its change
    /// `kept` is kept.
    Discarded {
        kept: Option<String>,
    },
    /// A run as the host keeps it now.
    Run(Run),
    RunSummary(RunSummary),
    Files(FilesFound),
    /// What a [`Request::OpenShell`] came to.
    Shell(ShellOutcome),
    /// The request cannot be carried out here, and why.
    Refused(Refusal),
}

/// What discarding a worktree would lose, as it is now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct AtRisk {
    /// Changed and untracked files, the first [`NAMED_PATHS`] of them
    /// named.
    pub changed: u32,
    pub paths: Vec<String>,
    /// Commits not in the branch it came from.
    pub unlanded: u32,
    /// Ignored files and directories (`.env` among them, as like as not),
    /// the first [`NAMED_PATHS`] of them named.
    pub ignored: u32,
    pub ignored_paths: Vec<String>,
    /// jj keeps the workspace's change, this one: only its ignored files
    /// are lost.
    pub kept: Option<String>,
    /// What `Request::Discard` accepts to discard just this.
    pub token: String,
}

/// What landing did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Landed {
    /// The commit holding the session's work.
    pub commit: String,
    /// The session's own branch it is on; jj's changes are on none.
    pub branch: Option<String>,
    /// The branch it came from, where it was to be brought.
    pub into: Option<String>,
    pub integration: Integration,
    /// The work is in its branch: the session is closed and its worktree
    /// gone.
    pub closed: bool,
}

/// What became of bringing landed work into the branch it came from.
/// Every outcome but `FastForward` and `Merged` leaves that branch as it
/// was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Integration {
    NotAsked,
    /// The branch holds the work already.
    Already,
    FastForward,
    Merged {
        merge: String,
    },
    /// The worktree came from a commit, or the branch is gone.
    NoBranch,
    /// The branch is checked out at `worktree`, which Collie never
    /// changes: merging it there is the user's.
    CheckedOut {
        worktree: String,
    },
    Conflicts {
        paths: Vec<String>,
    },
    /// The branch moved meanwhile.
    Moved,
    /// A hook changed what was committed: not what was reviewed.
    Altered,
}

/// The most paths a refusal names; it counts the rest.
pub const NAMED_PATHS: usize = 100;

/// Where the next page of a listing of changes starts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ChangesFrom {
    /// The state the listing is of, as its first page gave it.
    pub at: String,
    /// The files already had.
    pub after: u32,
}

/// The most files one [`ChangesPage`] holds.
pub const CHANGES_PAGE: u32 = 512;

/// The most hits one [`Request::Files`] is answered with.
pub const MOST_FILES: u16 = 50;

/// What a [`Request::Files`] found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct FilesFound {
    /// What names each of the session's roots, its workspace first.
    pub roots: Vec<String>,
    /// Best first.
    pub hits: Vec<FileHit>,
    /// Every root was listed whole; otherwise a hit may lie in a folder
    /// not reached yet, found by typing its path.
    pub complete: bool,
}

/// A file or folder found, in one of the session's roots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct FileHit {
    /// Index into [`FilesFound::roots`].
    pub root: u8,
    /// Relative to its root, `/` between its parts.
    pub path: String,
    pub dir: bool,
    /// Which characters of `path` matched (Unicode scalars, ascending).
    pub matched: Vec<u32>,
}

/// A page of a session's changes since its base.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ChangesPage {
    /// The commit the changes are from.
    pub base: String,
    /// The state of the workspace's files they are to: a git tree or a jj
    /// commit. A file's patch on Bulk names it, so what is listed and what
    /// is shown are of one moment.
    pub at: String,
    /// Every file's, not only this page's.
    pub total: ChangeTotals,
    /// From the `after` asked for, in order.
    pub files: Vec<FileChange>,
    /// More files follow these.
    pub more: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ChangeTotals {
    pub files: u32,
    /// Lines added and removed, binary files not counted.
    pub added: u64,
    pub removed: u64,
}

/// Why a request was refused: a [`Refused`] the client says in its own
/// words, and the host's own account, for logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Refusal {
    pub why: Refused,
    /// In English, for diagnostics; may name paths or quote an agent.
    pub detail: String,
}

impl Refusal {
    #[must_use]
    pub fn new(why: Refused, detail: impl Into<String>) -> Self {
        Self {
            why,
            detail: detail.into(),
        }
    }

    /// A refusal the client has no words of its own for.
    #[must_use]
    pub fn other(detail: impl Into<String>) -> Self {
        Self::new(Refused::Other, detail)
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

/// What a client can tell a person about a refusal. Fields carry only what
/// the person needs to see.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Refused {
    /// The host is not configured with this agent.
    NoSuchAgent {
        agent: String,
    },
    /// Not an absolute path to a directory on the host.
    NotADirectory {
        path: String,
    },
    /// Neither a repository alias of the host nor an absolute path.
    NoSuchRepository {
        repo: String,
    },
    NoSuchSession,
    /// The session's worker is not running.
    SessionNotLive,
    /// It must be shut down first.
    SessionLive,
    /// It is starting already.
    SessionStarting,
    /// The host has just started and is still finding its live workers.
    HostStarting,
    /// The session's worker went away or is not connected.
    WorkerGone,
    /// The session's worker did not answer in time: it may yet carry the
    /// command out.
    WorkerSilent,
    /// The worker or agent could not start the session.
    LaunchFailed,
    NoSuchApproval,
    /// The turn named is not the one running.
    TurnNotRunning,
    /// The agent refused or failed; `detail` has its words.
    Agent,
    /// The agent does not list the sessions it keeps.
    NoListing,
    /// No Collie host goes by this name.
    NoSuchHost {
        host: String,
    },
    UnreachableHost {
        host: String,
    },
    /// The connection to a host ended before it answered.
    LinkLost,
    /// The remote desktop needs a direct path, not a relay.
    DirectPathOnly,
    /// This host has no remote desktop.
    NoScreen,
    /// The remote desktop is not running.
    ScreenOff,
    /// Another device is using the remote desktop.
    ScreenBusy,
    /// The remote desktop failed to start or stop.
    ScreenFailed,
    /// A pairing PIN is four digits.
    BadPin,
    PairingFailed,
    /// The search failed.
    SearchFailed,
    /// The session's workspace is in no repository: it has no changes to
    /// tell.
    NotARepository,
    /// Only a session in a worktree of its own lands or is discarded.
    NotAWorktree,
    /// Its work landed or its worktree was discarded: it is closed.
    SessionClosed,
    /// Landing, discarding, renaming, resuming or deleting it, or opening
    /// its shell, is under way.
    SessionBusy,
    /// A title is one trimmed line of at most
    /// [`TITLE_MOST`](crate::event::TITLE_MOST) characters, never empty
    /// (`None` takes it back).
    BadTitle,
    /// The ID names a session deleted here: no session is made under it
    /// again.
    SessionDeleted,
    /// A snapshot's workspace is the run's copy: no shell is made in it.
    NoShellHere,
    /// Companion shells run in the worktree that closing would remove, and
    /// the request did not say to stop them: which, by number and tag.
    ShellsOpen {
        shells: Vec<(TermId, String)>,
    },
    /// Another live session works in the same workspace.
    WorkspaceShared,
    /// Other sessions, running or not, work inside this session's
    /// snapshot: they are deleted first.
    SnapshotInUse,
    /// Its collaboration tree has as many sessions alive on the host as
    /// one may: one of them ends first.
    TreeFull,
    /// The workspace is no longer what was reviewed: list its changes, or
    /// what discarding it loses, again.
    WorkspaceChanged,
    /// The base names no commit of the repository here; nothing is
    /// fetched.
    NoSuchBase {
        base: String,
    },
    /// The host keeps no such run.
    NoSuchRun,
    /// A run with this ID was asked for with other parameters.
    RunDiffers,
    /// A run has no member, or more than [`MAX_MEMBERS`](crate::run::MAX_MEMBERS).
    RunSize,
    /// The run still has members that may start, or that have sessions.
    RunInUse,
    /// Not served by this host, or not to this peer.
    NotServed,
    /// Nothing more specific; `detail` says what happened.
    Other,
}

/// What a client may ask of a live session: the worker requests a person
/// drives, nothing a session's own machinery uses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum SessionCommand {
    Prompt {
        id: PromptId,
        content: Vec<Part>,
    },
    Steer {
        turn: TurnId,
        content: Vec<Part>,
    },
    Cancel {
        turn: TurnId,
    },
    Abort,
    SetConfig {
        id: String,
        value: ConfigValue,
    },
    /// Ends the agent and its worker; the session stays, to resume or
    /// delete.
    Shutdown,
}

/// A session a client starts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct NewSession {
    /// The session to make, named by the client (a v7 ID of its clock):
    /// asking again with it answers the session already made, never a
    /// second one, so a client that lost the answer can ask again.
    pub session: SessionId,
    /// One of the agents in the host's [`Notice::Agents`].
    pub agent: String,
    pub place: Place,
    /// The agent's mode to set before the prompt, a value of its mode
    /// option.
    pub mode: Option<String>,
    /// The first prompt; empty starts the session idle.
    pub prompt: Vec<Part>,
    /// The first prompt's ID, named by the client: asked again after its
    /// start failed, the worker takes the prompt at most once.
    pub prompt_id: PromptId,
    /// The size its companion shell starts at, if the client knows where it
    /// will show it.
    pub shell: Option<TermSize>,
}

/// What came of a deleted session's companion shells.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ShellCleanup {
    pub stopped: Vec<TermId>,
    /// Kept running, as the user's own, belonging to no session.
    pub kept: Vec<TermId>,
    /// Those that could not be stopped or released, and why.
    pub failed: Vec<(TermId, String)>,
    /// Why its companions could not be looked at: nothing was done to
    /// them yet, and the host tries again for a while on its own.
    pub unseen: Option<String>,
    /// Shells it was seeing to as the host stopped, gone as it started
    /// again: whether they stopped or exited on their own is not known.
    /// Nothing is left to try for them.
    pub uncertain: Vec<TermId>,
    /// Where the host is with it.
    pub phase: CleanupPhase,
}

/// Where a host is with a deleted session's companion shells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum CleanupPhase {
    /// Not all seen to yet, and the host goes on trying on its own.
    InProgress,
    /// Not all seen to, and the host has given up trying on its own: only
    /// [`Request::RetryShellCleanup`] tries again.
    Exhausted,
    /// Every shell seen to: nothing is left to try.
    #[default]
    Settled,
}

impl ShellCleanup {
    /// Every shell seen to: nothing left to try again.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.unseen.is_none() && self.failed.is_empty()
    }
}

/// How asking for a session's companion shell came out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ShellOutcome {
    /// It runs as `term`, made now if `created`, else found as it was.
    Opened { term: TermId, created: bool },
    /// It has several: none was made, and none is chosen for the client.
    Choose(Vec<TermId>),
    /// Starting it was not answered in time: it may still start, and it
    /// shows in the host's terminals if it does. Nothing is tried again.
    Unknown,
    /// It could not be started, and why.
    Failed(String),
}

/// A session an agent keeps itself, and the Collie session it already
/// is, if it was imported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Importable {
    pub session: AgentSession,
    pub imported: Option<SessionId>,
}

/// A session an agent keeps itself, as its ACP `session/list` says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct AgentSession {
    /// The agent's own ID for it.
    pub id: String,
    /// Its working directory, absolute.
    pub cwd: String,
    pub title: Option<String>,
    /// When it was last active, if the agent says and it reads as a time.
    pub updated: Option<UnixMillis>,
    /// The other directories it works in, in the agent's order.
    pub dirs: Vec<String>,
}

/// Where a new session works.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Place {
    /// An existing directory of the host, as it is.
    Directory { path: String },
    /// A worktree of its own on a new branch: `repo` is one of the host's
    /// [`Notice::Repos`] aliases or an absolute path, `base` a revision the
    /// repository resolves (its `HEAD` when `None`).
    Worktree { repo: String, base: Option<String> },
}

/// A message whose text matched a [`Request::Search`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SearchHit {
    pub session: SessionId,
    pub message: MessageId,
    pub snippet: String,
}

/// A session of the host as the Inbox shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct HostSession {
    pub id: SessionId,
    pub title: String,
    pub agent: String,
    pub workspace: Workspace,
    /// The session that spawned it, possibly on another host.
    pub parent: Option<SessionRef>,
    pub liveness: Liveness,
    pub running: Option<TurnId>,
    /// The latest turn that ended.
    pub ended: Option<TurnId>,
    /// Prompts waiting for the next turn.
    pub queued: u32,
    /// Approvals waiting for a person.
    pub approvals: u32,
    /// The run it is a member of.
    pub run: Option<RunMember>,
    /// The highest `updated_seq` of its log: a client's mirror is current
    /// when it holds this much.
    pub max_seq: Seq,
    pub updated_at: UnixMillis,
}

/// What a host tells its peers without being asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Notice {
    /// Every approval waiting on the host, to a client after its first
    /// [`Notice::Welcome`]: it replaces what the client knew of the host's.
    /// [`Notice::Approval`] and [`Notice::Cancel`] follow each change.
    Approvals(Vec<PendingApproval>),
    /// An approval waits for a decision, sent to every client when asked.
    Approval(PendingApproval),
    /// An approval no longer needs deciding: decided elsewhere, expired or
    /// withdrawn.
    Cancel {
        host: DeviceId,
        request_id: RequestId,
    },
    /// A host's first frame on every Ch0, and again whenever the hosts it
    /// knows change.
    Welcome(PeerWelcome),
    /// A host's repository aliases, after its first [`Notice::Welcome`]:
    /// the names only, never their paths.
    Repos(Vec<String>),
    /// How the network reaches the receiver from the sending host, after
    /// the first [`Notice::Welcome`] and on every change.
    Path(PathKind),
    /// Every session of the host, to a client after its first
    /// [`Notice::Welcome`], in parts numbered from 0, each under
    /// [`PAGE_BYTES`]: the `last` completes the list, which replaces what
    /// the client knew of the host's. [`Notice::Session`] and
    /// [`Notice::SessionGone`] follow each change.
    Sessions {
        part: u32,
        page: Vec<HostSession>,
        last: bool,
    },
    Session(HostSession),
    SessionGone(SessionId),
    /// Every run the host keeps, to a client after
    /// [`Notice::Sessions`], in parts as they are. [`Notice::Run`] and
    /// [`Notice::RunGone`] follow each change.
    Runs {
        part: u32,
        page: Vec<Run>,
        last: bool,
    },
    Run(Run),
    RunGone(RunId),
    /// The agents the host can start, to a client after its first
    /// [`Notice::Welcome`]. [`Notice::Repos`] follows it too.
    Agents(Vec<String>),
    /// To a local client (one on the host's own computer), after
    /// [`Notice::Agents`] and [`Notice::Repos`]: the host has found its
    /// workers, so it answers for every session. Sent once.
    Ready,
    /// To the client that created `session`: how starting its companion
    /// shell came out.
    Companion {
        session: SessionId,
        outcome: ShellOutcome,
    },
    /// To the clients that deleted `session`: how seeing to its companion
    /// shells, tried again unasked, came out at last: all seen to, or
    /// what still is not, for [`Request::RetryShellCleanup`].
    ShellCleanup {
        session: SessionId,
        cleanup: ShellCleanup,
    },
    /// From a host: its session `caller` gives way in `cycle`, a deadlock
    /// found after its waits were made, and no longer waits for `target`, a
    /// session of the receiver. The waits it forwarded there as `asked`
    /// (and no others) end, answered as deadlocked.
    Withdraw {
        caller: SessionRef,
        target: SessionRef,
        cycle: Vec<SessionRef>,
        asked: Vec<u64>,
    },
    /// From a host: its agent `caller` no longer waits for the request it
    /// forwarded as `asked` (the call was cancelled). It ends, answered as
    /// cancelled.
    CancelWait {
        caller: SessionRef,
        asked: u64,
    },
}

/// Who the sending host is and which other hosts the receiver can reach.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PeerWelcome {
    pub device_id: DeviceId,
    /// What the network calls this host.
    pub label: String,
    /// The device welcomed, as this host knows it.
    pub you: DeviceId,
    /// Every other device of the network in a Collie role but `Client`.
    pub hosts: Vec<KnownPeer>,
    /// The host shows its desktop: it serves [`Request::ScreenStart`].
    pub desktop: bool,
}

/// A device of the network as a host sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct KnownPeer {
    pub id: DeviceId,
    pub label: String,
    /// Its network addresses, as text (`100.64.0.1`, `fd7a::1`).
    pub addrs: Vec<String>,
    pub role: PeerRole,
}

/// The part a device plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum PeerRole {
    Host,
    Client,
}

/// The network path between two devices.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum PathKind {
    Direct,
    /// Through a relay server of the network, named by its region.
    Relay {
        region: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PendingApproval {
    pub host: DeviceId,
    pub session: SessionId,
    pub request_id: RequestId,
    pub fence_epoch: FenceEpoch,
    pub context: ApprovalContext,
}

/// A probe of the edge-chasing deadlock detection: `origin` waits, and the
/// chain of waits from it has reached `target` on the receiving host by
/// way of `path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Probe {
    pub origin: SessionRef,
    pub target: SessionRef,
    /// Every session the chain went through, `origin` first.
    pub path: Vec<SessionRef>,
    pub hops_left: u8,
    /// Follow only waits already made: a wait probed again, in the
    /// background, never acts on a wait still being admitted, which its
    /// own probes settle.
    pub settled_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Probed {
    /// The chain comes back to the origin: the cycle, origin first and
    /// last.
    Cycle(Vec<SessionRef>),
    /// No cycle found, or the search gave up (hops, time): never a false
    /// deadlock.
    Clear,
}

/// `items` in parts of at most [`PAGE_BYTES`] encoded, in order: at least
/// one, the last perhaps empty.
#[must_use]
pub fn pages<T: Serialize>(items: Vec<T>) -> Vec<Vec<T>> {
    let mut pages = Vec::new();
    let (mut page, mut bytes) = (Vec::new(), 0);
    for item in items {
        let size = crate::codec::encode(&item).len();
        if !page.is_empty() && bytes + size > PAGE_BYTES {
            pages.push(std::mem::take(&mut page));
            bytes = 0;
        }
        bytes += size;
        page.push(item);
    }
    pages.push(page);
    pages
}

#[cfg(test)]
mod paging {
    use super::{PAGE_BYTES, pages};

    #[test]
    fn a_listing_is_told_in_parts_under_the_budget_in_order() {
        assert_eq!(pages(Vec::<String>::new()), [Vec::<String>::new()]);
        // Three to a part, with what encoding adds.
        let item = "x".repeat(PAGE_BYTES / 4);
        let items: Vec<String> = (0..7).map(|i| format!("{i}{item}")).collect();
        let told = pages(items.clone());
        assert_eq!(told.len(), 3);
        assert!(
            told.iter()
                .all(|p| crate::codec::encode(p).len() <= PAGE_BYTES + 8)
        );
        assert_eq!(told.concat(), items);
        // One item over the budget is a part of its own.
        let big = "y".repeat(PAGE_BYTES + 1);
        assert_eq!(
            pages(vec![big.clone(), "z".to_owned()]),
            [vec![big], vec!["z".to_owned()]]
        );
    }
}
