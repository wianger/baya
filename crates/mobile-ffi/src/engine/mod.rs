//! The phone's engine (design §7, §9): links to every host it knows,
//! what each says on Ch0 (its sessions, approvals, agents and repos), the
//! sessions the phone has open (history through Bulk into `mirror.db`,
//! then Ch1, folded by core-reducer), and terminals over Ch2.
//!
//! One actor owns all of it; links feed it messages and it reports
//! [`Update`]s. It knows nothing of `UniFFI` or of how hosts are dialed: a
//! [`Dialer`] makes links, so tests run it against collied in memory.

mod images;
mod link;
mod mirror;
mod sessions;
mod terms;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
pub use term_render::image::Wanted;

use core_ports::{CloseReason, Transport};
use core_schema::bulk::{FileEnd, FileSource};
use core_schema::control::{
    ChangesFrom, CleanupPhase, Control, HostSession, KnownPeer, NewSession, Notice, PathKind,
    PeerRole, PendingApproval, Reply, Request, SessionCommand, ShellCleanup,
};
use core_schema::control::{Refusal, Refused};
use core_schema::event::Decision;
use core_schema::ids::{
    BlobHash, DeviceId, FenceEpoch, ImageKey, RequestId, RunId, SessionId, TermId, UnixMillis,
};
use core_schema::run::{NewRun, Run};
use core_schema::term::TermEntry;
use store_sqlite::{Mirror, PhoneHosts};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;

pub use sessions::{OpenSession, Phase};

use link::{Down, Linked, Verdict};

/// Changes are told at most this often.
const FLUSH_EVERY: Duration = Duration::from_millis(33);
/// How often links are checked while the app is away: the phone's radio
/// sleeps between checks, and a lost link is noticed within this.
pub const AWAY_PACE: Duration = Duration::from_secs(120);

/// Makes links to hosts.
pub trait Dialer: Send + Sync + 'static {
    type Link: Transport + 'static;
    /// Links to the host at `address`.
    fn dial(&self, address: &str) -> impl Future<Output = Result<Self::Link, DialFailure>> + Send;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialFailure {
    /// The host runs a build that speaks another protocol.
    VersionMismatch {
        peer_build: String,
    },
    Failed(String),
}

/// Where the phone dials.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Target {
    /// An address the user added.
    Seed(String),
    /// A host another host told about, at the addresses it was told at.
    Known(DeviceId),
}

/// A dial loop the engine keeps.
struct Follow {
    task: AbortHandle,
    /// Its own: what a loop let go of says is not taken for the next's.
    lifetime: u64,
    /// The addresses it dials, as they change.
    addresses: watch::Sender<Vec<String>>,
}

/// What the phone asks a host on Ch0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Create(NewSession),
    Command {
        session: SessionId,
        command: SessionCommand,
    },
    Resume {
        session: SessionId,
    },
    /// Its companion shells tagged in `stop_shells` are stopped; the
    /// others kept as the user's own.
    Delete {
        session: SessionId,
        stop_shells: Vec<String>,
    },
    /// A deleted session's companion shells, given up on, seen to again.
    RetryShellCleanup {
        session: SessionId,
    },
    /// The session's companion shell: found, chosen among, or opened.
    OpenShell {
        session: SessionId,
    },
    Search {
        query: String,
        limit: u32,
    },
    /// The sessions an agent of the host keeps itself.
    Importable {
        agent: String,
        only: Option<String>,
    },
    /// One of them, as a session of the host's.
    Import {
        agent: String,
        agent_session: String,
        only: Option<String>,
    },
    /// A page of what a session changed in its workspace.
    Changes {
        session: SessionId,
        more_of: Option<ChangesFrom>,
    },
    Land {
        session: SessionId,
        at: String,
        message: String,
        integrate: bool,
    },
    Discard {
        session: SessionId,
        accept: Option<String>,
    },
    CreateRun(NewRun),
    CancelRun {
        run: RunId,
    },
    ForgetRun {
        run: RunId,
    },
    RunSummary {
        run: RunId,
    },
    Files {
        session: SessionId,
        query: String,
        limit: u16,
    },
    Resolve {
        session: SessionId,
        request_id: RequestId,
        fence_epoch: FenceEpoch,
        decision: Decision,
    },
    /// The host's desktop: its main screen, as it is (design §8).
    ScreenStart,
    /// The PIN the phone's streaming client pairs with, under the hold the
    /// start gave.
    ScreenPair {
        hold: u64,
        pin: String,
        attempt: u64,
    },
    /// Done with the screen held by `hold`.
    ScreenStop {
        hold: u64,
    },
}

/// A host as the phone sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostState {
    pub id: DeviceId,
    pub label: String,
    /// Where it was reached, or would be.
    pub address: String,
    pub linked: bool,
    pub path: Option<PathKind>,
    pub rtt: Option<Duration>,
    pub agents: Vec<String>,
    pub repos: Vec<String>,
    /// It shows its desktop (design §8).
    pub desktop: bool,
    /// Why it was last not reached, while it is not linked.
    pub problem: Option<DialFailure>,
}

/// An address the user added that has not reached a host yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreached {
    pub address: String,
    /// Why the last attempt failed.
    pub problem: Option<DialFailure>,
}

/// What the engine reports.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// Every host, and every address not reached yet.
    Hosts {
        hosts: Vec<HostState>,
        unreached: Vec<Unreached>,
        /// This device, once a host has said who it is.
        me: Option<DeviceId>,
    },
    /// A host's sessions changed.
    Sessions {
        host: DeviceId,
        upserted: Vec<HostSession>,
        removed: Vec<SessionId>,
    },
    /// A host is forgotten: all the app kept of it goes, its sessions,
    /// runs and terminals. Said once, after the store has it.
    HostForgotten { host: DeviceId },
    /// A host edit ([`Engine::add_host`], [`Engine::forget_address`],
    /// [`Engine::forget_host`]) saved, or why not: then nothing changed.
    Edited { ticket: u64, error: Option<String> },
    /// A host's parallel runs changed.
    Runs {
        host: DeviceId,
        upserted: Vec<Run>,
        removed: Vec<RunId>,
    },
    /// Every approval waiting, on every host.
    Approvals(Vec<PendingApproval>),
    /// The answer to an [`Ask`].
    Answer { ticket: u64, reply: Reply },
    /// How deleting a session from this device came out, its shells and
    /// all, unasked: the host said so as it stopped trying, or when looked
    /// up once the link was back (its answer to the delete lost with the
    /// link). `Err`: the host says the session was not deleted, or knows
    /// no deletion of it.
    ShellCleanup {
        host: DeviceId,
        session: SessionId,
        cleanup: Result<ShellCleanup, Refusal>,
    },
    /// An open session as it stands.
    Session(Arc<OpenSession>),
    /// A host's terminals; `Err` while it cannot reach them.
    Terms {
        host: DeviceId,
        terms: Result<Vec<TermEntry>, String>,
    },
    /// The answer to a terminal run.
    Ran {
        ticket: u64,
        result: Result<TermId, String>,
    },
    /// The answer to a terminal kill.
    Killed {
        ticket: u64,
        result: Result<(), String>,
    },
    /// An attached terminal's screen.
    Screen {
        host: DeviceId,
        term: TermId,
        screen: Arc<core_reducer::Screen>,
    },
    /// The history held near an attached terminal's view.
    Backlog {
        host: DeviceId,
        term: TermId,
        backlog: Arc<core_reducer::backlog::Backlog>,
    },
    /// A terminal can no longer be watched; its last frame came before.
    Detached {
        host: DeviceId,
        term: TermId,
        why: String,
    },
    /// Whether what is typed into the terminal goes to it: its screen is
    /// the host's of now. Not while the link is down, or the terminal is
    /// being attached again.
    TermLive {
        host: DeviceId,
        term: TermId,
        live: bool,
    },
    /// Input to the terminal was not sent, and will not be.
    Unsent { host: DeviceId, term: TermId },
    /// The answer to an upload.
    Uploaded {
        ticket: u64,
        result: Result<BlobHash, String>,
    },
    /// A blob's bytes, checked against its hash, or why not.
    Fetched {
        ticket: u64,
        result: Result<Vec<u8>, String>,
    },
    /// A file's patch, or why not.
    Patched {
        ticket: u64,
        result: Result<Patch, String>,
    },
    /// A file for a viewer, or why not.
    FileRead {
        ticket: u64,
        result: Result<(Vec<u8>, FileEnd), String>,
    },
    /// An image a terminal's view wants, decoded; `None` when it will not
    /// come.
    Image {
        host: DeviceId,
        term: TermId,
        key: ImageKey,
        image: Option<Arc<term_render::image::Bitmap>>,
    },
    /// A terminal image's original, as PNG, for the image viewer.
    ImageRead {
        ticket: u64,
        result: Result<Vec<u8>, String>,
    },
}

/// Which file's patch of a session's changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchOf {
    pub session: SessionId,
    /// The state the changes were listed at.
    pub at: String,
    pub path: String,
    /// Where it was renamed or copied from.
    pub from: Option<String>,
}

/// A file's patch, as a host sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub text: Vec<u8>,
    /// The host cut it at its limit.
    pub cut: bool,
}

/// What the engine is told.
pub(crate) enum Msg {
    // From the phone.
    AddHost {
        address: String,
        ticket: u64,
    },
    ForgetAddress {
        address: String,
        ticket: u64,
    },
    ForgetHost {
        host: DeviceId,
        ticket: u64,
    },
    Away(bool),
    Ask {
        host: DeviceId,
        ticket: u64,
        ask: Ask,
    },
    Open {
        host: DeviceId,
        session: SessionId,
    },
    Close {
        host: DeviceId,
        session: SessionId,
    },
    Upload {
        host: DeviceId,
        ticket: u64,
        mime: String,
        bytes: Vec<u8>,
    },
    Fetch {
        host: DeviceId,
        ticket: u64,
        hash: BlobHash,
        size: u64,
    },
    FetchPatch {
        host: DeviceId,
        ticket: u64,
        patch: PatchOf,
    },
    ReadFile {
        host: DeviceId,
        ticket: u64,
        source: FileSource,
        around: Option<u32>,
    },
    CancelFetch(u64),
    Term(terms::TermMsg),
    Images(images::ImageMsg),
    // From links.
    DialFailed {
        target: Target,
        lifetime: u64,
        failure: DialFailure,
    },
    Linked {
        target: Target,
        lifetime: u64,
        /// The address that answered.
        address: String,
        host: DeviceId,
        linked: Linked,
        decide: oneshot::Sender<Verdict>,
    },
    Unlinked {
        host: DeviceId,
        conn: u64,
        why: String,
    },
    Rtt {
        host: DeviceId,
        conn: u64,
        rtt: Duration,
    },
    Down {
        host: DeviceId,
        conn: u64,
        down: Down,
    },
    // From the engine itself.
    Loaded(mirror::Loaded),

    Flush,
    /// Watch a session again, its last watch having failed.
    Rewatch {
        host: DeviceId,
        session: SessionId,
    },
}

/// The engine: drop it to stop every link.
pub struct Engine {
    msgs: mpsc::UnboundedSender<Msg>,
    task: AbortHandle,
    /// The last terminal view number given.
    views: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Engine {
    /// Starts linking to the hosts in `hosts`, reporting to `updates`.
    /// Needs a Tokio runtime.
    ///
    /// # Errors
    /// `hosts.db` cannot be read.
    pub fn start<D: Dialer>(
        dialer: D,
        hosts: PhoneHosts,
        mirror: Mirror,
        updates: impl Fn(Update) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let (msgs, inbox) = mpsc::unbounded_channel();
        let mut state = State::new(
            Arc::new(dialer),
            hosts,
            mirror,
            Box::new(updates),
            msgs.clone(),
        )?;
        let task = tokio::spawn(async move {
            state.begin();
            state.run(inbox).await;
        })
        .abort_handle();
        Ok(Self {
            msgs,
            task,
            views: std::sync::atomic::AtomicU64::new(0),
        })
    }

    fn send(&self, msg: Msg) {
        let _ = self.msgs.send(msg);
    }

    /// Links to `address` (an IP address or a MagicDNS name) from now on;
    /// answered with [`Update::Edited`] under `ticket`.
    pub fn add_host(&self, address: String, ticket: u64) {
        self.send(Msg::AddHost { address, ticket });
    }

    /// Stops trying `address`, an address the user added; answered with
    /// [`Update::Edited`] under `ticket`.
    pub fn forget_address(&self, address: String, ticket: u64) {
        self.send(Msg::ForgetAddress { address, ticket });
    }

    /// Forgets `host` and all the phone keeps of it, unless another host
    /// is linked as well (see [`State::forget_host`]); answered with
    /// [`Update::Edited`] under `ticket`.
    pub fn forget_host(&self, host: DeviceId, ticket: u64) {
        self.send(Msg::ForgetHost { host, ticket });
    }

    /// Whether the app is away: every link is checked at [`AWAY_PACE`]
    /// then, and at its own heartbeat otherwise.
    pub fn set_away(&self, away: bool) {
        self.send(Msg::Away(away));
    }

    /// Asks `host`; the answer comes as [`Update::Answer`] with `ticket`.
    pub fn ask(&self, host: DeviceId, ticket: u64, ask: Ask) {
        self.send(Msg::Ask { host, ticket, ask });
    }

    /// Shows `session` of `host` until closed: its history, then live.
    pub fn open(&self, host: DeviceId, session: SessionId) {
        self.send(Msg::Open { host, session });
    }

    pub fn close(&self, host: DeviceId, session: SessionId) {
        self.send(Msg::Close { host, session });
    }

    /// Stores `bytes` on `host` as a blob; the answer comes as
    /// [`Update::Uploaded`] with `ticket`.
    pub fn upload(&self, host: DeviceId, ticket: u64, mime: String, bytes: Vec<u8>) {
        self.send(Msg::Upload {
            host,
            ticket,
            mime,
            bytes,
        });
    }

    /// Pulls the blob `hash` of `size` bytes from `host`; it comes as
    /// [`Update::Fetched`] with `ticket`.
    pub fn fetch(&self, host: DeviceId, ticket: u64, hash: BlobHash, size: u64) {
        self.send(Msg::Fetch {
            host,
            ticket,
            hash,
            size,
        });
    }

    /// Pulls one file's patch from a session's changes; it comes as
    /// [`Update::Patched`] with `ticket`.
    pub fn fetch_patch(&self, host: DeviceId, ticket: u64, patch: PatchOf) {
        self.send(Msg::FetchPatch {
            host,
            ticket,
            patch,
        });
    }

    /// Reads a file of the host for a viewer; it comes as
    /// [`Update::FileRead`] with `ticket`.
    pub fn read_file(&self, host: DeviceId, ticket: u64, source: FileSource, around: Option<u32>) {
        self.send(Msg::ReadFile {
            host,
            ticket,
            source,
            around,
        });
    }

    /// No one waits for the blob [`Engine::fetch`] or the patch
    /// [`Engine::fetch_patch`] asked with `ticket` any more: the host stops
    /// sending it, and nothing is told of it.
    pub fn cancel_fetch(&self, ticket: u64) {
        self.send(Msg::CancelFetch(ticket));
    }

    /// The view of `term` wants images `keys` (in view first), decoded to
    /// fit `long_side`: [`Update::Image`] for each.
    pub fn want_images(&self, host: DeviceId, term: TermId, wanted: Vec<Wanted>, long_side: u32) {
        self.send(Msg::Images(images::ImageMsg::Want {
            host,
            term,
            wanted,
            long_side,
        }));
    }

    /// Image `key` of `term` as the host has it, for the image viewer:
    /// [`Update::ImageRead`] with `ticket`.
    pub fn read_image(&self, host: DeviceId, term: TermId, key: ImageKey, ticket: u64) {
        self.send(Msg::Images(images::ImageMsg::Read {
            host,
            term,
            key,
            ticket,
        }));
    }

    /// Follows `host`'s terminal list, until as many [`Self::unlist_terms`].
    pub fn list_terms(&self, host: DeviceId) {
        self.send(Msg::Term(terms::TermMsg::List { host }));
    }

    /// One that followed `host`'s terminal list no longer does.
    pub fn unlist_terms(&self, host: DeviceId) {
        self.send(Msg::Term(terms::TermMsg::Unlist { host }));
    }

    /// Starts a terminal; the answer comes as [`Update::Ran`].
    pub fn run_term(&self, host: DeviceId, ticket: u64, spec: RunTerm) {
        self.send(Msg::Term(terms::TermMsg::Run { host, ticket, spec }));
    }

    /// A number for a new terminal view, no other's.
    pub fn new_view(&self) -> u64 {
        self.views
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
    }

    /// Watches a terminal for view `view`, in place of any other:
    /// [`Update::Screen`] until detached.
    pub fn attach(&self, host: DeviceId, term: TermId, view: u64) {
        self.send(Msg::Term(terms::TermMsg::Attach { host, term, view }));
    }

    /// The view stops watching; nothing, if another took its place.
    pub fn detach(&self, host: DeviceId, term: TermId, view: u64) {
        self.send(Msg::Term(terms::TermMsg::Detach { host, term, view }));
    }

    /// Types into an attached terminal: [`Update::Unsent`] if it is not
    /// taken now.
    pub fn input(&self, host: DeviceId, term: TermId, view: u64, bytes: Vec<u8>) {
        self.send(Msg::Term(terms::TermMsg::Input {
            host,
            term,
            view,
            bytes,
        }));
    }

    /// Gives an attached terminal this size.
    pub fn resize(&self, host: DeviceId, term: TermId, view: u64, cols: u16, rows: u16) {
        self.send(Msg::Term(terms::TermMsg::Resize {
            host,
            term,
            view,
            cols,
            rows,
        }));
    }

    /// Ends `term`'s program: [`Update::Killed`] with `ticket` says how
    /// it went.
    pub fn kill(&self, host: DeviceId, ticket: u64, term: TermId) {
        self.send(Msg::Term(terms::TermMsg::Kill { host, ticket, term }));
    }

    /// The view of an attached terminal shows rows `from..to` of its
    /// history: [`Update::Backlog`] once more of what is around them is
    /// held.
    pub fn look(
        &self,
        host: DeviceId,
        term: TermId,
        from: core_schema::term::RowId,
        to: core_schema::term::RowId,
    ) {
        self.send(Msg::Term(terms::TermMsg::Look {
            host,
            term,
            from,
            to,
        }));
    }
}

pub use terms::RunTerm;

/// What is known of a host while linked.
#[derive(Default)]
struct Host {
    label: Option<String>,
    address: String,
    link: Option<Linked>,
    /// The number of its link, while it has one: what an older link of
    /// it says is not taken.
    conn: u64,
    path: Option<PathKind>,
    rtt: Option<Duration>,
    agents: Vec<String>,
    repos: Vec<String>,
    /// It shows its desktop, as its welcome said.
    desktop: bool,
    sessions: BTreeMap<SessionId, HostSession>,
    runs: BTreeMap<RunId, Run>,
    /// The parts of a listing told so far.
    sessions_told: Paging<HostSession>,
    runs_told: Paging<Run>,
}

/// What a host told of its runs.
enum RunsTold {
    All(Vec<Run>),
    One(Run),
    Gone(RunId),
}

/// A listing told in parts: the next part expected, and what came.
#[derive(Debug)]
struct Paging<T> {
    next: u32,
    items: Vec<T>,
}

impl<T> Default for Paging<T> {
    fn default() -> Self {
        Self {
            next: 0,
            items: Vec::new(),
        }
    }
}

impl<T> Paging<T> {
    /// Part `part` came: the whole listing once it is the last. Part 0
    /// begins it afresh; one out of turn is dropped, with what came
    /// before it, until a part 0.
    fn part(&mut self, part: u32, page: Vec<T>, last: bool) -> Option<Vec<T>> {
        if part == 0 {
            self.items.clear();
        } else if part != self.next {
            self.items.clear();
            self.next = 0;
            return None;
        }
        self.items.extend(page);
        self.next = part + 1;
        if !last {
            return None;
        }
        self.next = 0;
        Some(std::mem::take(&mut self.items))
    }
}

/// The milliseconds since the Unix epoch.
fn now() -> UnixMillis {
    UnixMillis(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
    )
}

impl Ask {
    /// What it asks on the wire.
    fn request(self) -> Request {
        match self {
            Ask::Create(new) => Request::Create(new),
            Ask::Command { session, command } => Request::Command { session, command },
            Ask::Resume { session } => Request::Resume { session },
            Ask::Delete {
                session,
                stop_shells,
            } => Request::Delete {
                session,
                stop_shells,
            },
            Ask::RetryShellCleanup { session } => Request::RetryShellCleanup { session },
            // Sized once the phone shows it.
            Ask::OpenShell { session } => Request::OpenShell {
                session,
                size: None,
            },
            Ask::Search { query, limit } => Request::Search { query, limit },
            Ask::Importable { agent, only } => Request::Importable { agent, only },
            Ask::Changes { session, more_of } => Request::Changes { session, more_of },
            Ask::Land {
                session,
                at,
                message,
                integrate,
            } => Request::Land {
                session,
                at,
                message,
                integrate,
                stop_shells: Vec::new(),
            },
            Ask::Discard { session, accept } => Request::Discard {
                session,
                accept,
                stop_shells: Vec::new(),
            },
            Ask::CreateRun(new) => Request::CreateRun(new),
            Ask::CancelRun { run } => Request::CancelRun { run },
            Ask::ForgetRun { run } => Request::ForgetRun { run },
            Ask::RunSummary { run } => Request::RunSummary { run },
            Ask::Files {
                session,
                query,
                limit,
            } => Request::Files {
                session,
                query,
                limit,
            },
            Ask::Import {
                agent,
                agent_session,
                only,
            } => Request::Import {
                agent,
                agent_session,
                only,
            },
            Ask::Resolve {
                session,
                request_id,
                fence_epoch,
                decision,
            } => Request::Resolve {
                session,
                request_id,
                fence_epoch,
                decision,
            },
            Ask::ScreenStart => Request::ScreenStart,
            Ask::ScreenPair { hold, pin, attempt } => Request::ScreenPair { hold, pin, attempt },
            Ask::ScreenStop { hold } => Request::ScreenStop { hold },
        }
    }
}

/// What a request answered with a session's shell cleanup asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CleanupAsk {
    Delete,
    /// How a delete whose answer was lost ended.
    LookUp,
    /// The shells seen to again.
    Retry,
}

struct State<D: Dialer> {
    dialer: Arc<D>,
    store: PhoneHosts,
    mirror: mirror::Writer,
    updates: Box<dyn Fn(Update) + Send + Sync>,
    msgs: mpsc::UnboundedSender<Msg>,
    seeds: BTreeSet<String>,
    /// Hosts the Tailnet's hosts told about.
    known: BTreeMap<DeviceId, KnownPeer>,
    /// This device, as the hosts know it.
    me: Option<DeviceId>,
    /// How often links are checked: [`AWAY_PACE`] while the app is away,
    /// each link's own heartbeat otherwise.
    pace: Option<Duration>,
    targets: BTreeMap<Target, Follow>,
    /// The last dial loop's lifetime, and the last link's number.
    lifetimes: u64,
    conns: u64,
    /// The host each linked target reached.
    reached: BTreeMap<Target, DeviceId>,
    /// Why each target was last not reached.
    failures: BTreeMap<Target, DialFailure>,
    /// The host each address the user added has reached, once it has:
    /// shown as that host from then on, never as an address of its own.
    seeded: BTreeMap<String, DeviceId>,
    hosts: BTreeMap<DeviceId, Host>,
    /// Targets waiting for a host's link to end.
    waiting: BTreeMap<DeviceId, Vec<oneshot::Sender<()>>>,
    approvals: BTreeMap<(DeviceId, RequestId), PendingApproval>,
    next_request: u32,
    /// The ticket each Ch0 request in flight answers.
    pending: BTreeMap<(DeviceId, u32), u64>,
    /// The requests in flight answered with a session's shell cleanup,
    /// and what each asked.
    cleanups: BTreeMap<(DeviceId, u32), (SessionId, CleanupAsk)>,
    /// The deletes asked from here whose end is not known yet, as
    /// `hosts.db` keeps them: kept before each is sent, looked up whenever
    /// their host's link is back (never asked again), let go once all its
    /// shells are seen to or the host says it was never done.
    deleting: BTreeSet<(DeviceId, SessionId)>,
    sessions: sessions::Sessions,
    terms: terms::Terms,
    images: images::Images,
    hosts_dirty: bool,
    approvals_dirty: bool,
    flushing: bool,
}

impl<D: Dialer> Drop for State<D> {
    fn drop(&mut self) {
        for follow in self.targets.values() {
            follow.task.abort();
        }
        for link in self.hosts.values().filter_map(|h| h.link.as_ref()) {
            (link.close)(CloseReason::Normal);
        }
    }
}

impl<D: Dialer> State<D> {
    fn new(
        dialer: Arc<D>,
        store: PhoneHosts,
        mirror: Mirror,
        updates: Box<dyn Fn(Update) + Send + Sync>,
        msgs: mpsc::UnboundedSender<Msg>,
    ) -> Result<Self, String> {
        let seeds = store
            .seeds()
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
        let known = store
            .hosts()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|p| (p.id, p))
            .collect();
        let seeded = store
            .seed_hosts()
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
        let deleting = store
            .deleting()
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
        Ok(Self {
            dialer,
            store,
            mirror: mirror::Writer::start(mirror, msgs.clone()),
            updates,
            msgs,
            seeds,
            known,
            me: None,
            pace: None,
            targets: BTreeMap::new(),
            lifetimes: 0,
            conns: 0,
            reached: BTreeMap::new(),
            failures: BTreeMap::new(),
            seeded,
            hosts: BTreeMap::new(),
            waiting: BTreeMap::new(),
            approvals: BTreeMap::new(),
            next_request: 0,
            pending: BTreeMap::new(),
            cleanups: BTreeMap::new(),
            deleting,
            sessions: sessions::Sessions::default(),
            terms: terms::Terms::default(),
            images: images::Images::default(),
            hosts_dirty: true,
            approvals_dirty: false,
            flushing: false,
        })
    }

    fn begin(&mut self) {
        self.retarget();
        self.dirty_hosts();
    }

    async fn run(&mut self, mut inbox: mpsc::UnboundedReceiver<Msg>) {
        while let Some(msg) = inbox.recv().await {
            self.handle(msg);
        }
    }

    fn tell(&self, update: Update) {
        (self.updates)(update);
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::AddHost { address, ticket } => {
                let added = self.add_seed(address.trim());
                self.edited(ticket, added);
            }
            Msg::ForgetAddress { address, ticket } => {
                let forgotten = self.forget_seed(&address);
                self.edited(ticket, forgotten);
            }
            Msg::ForgetHost { host, ticket } => {
                let forgotten = self.forget_host(host);
                self.edited(ticket, forgotten);
            }
            Msg::Away(away) => {
                let pace = away.then_some(AWAY_PACE);
                if std::mem::replace(&mut self.pace, pace) != pace {
                    for link in self.hosts.values().filter_map(|h| h.link.as_ref()) {
                        (link.pace)(pace);
                    }
                }
            }
            Msg::Ask { host, ticket, ask } => self.ask(host, ticket, ask),
            Msg::Open { host, session } => self.open(host, session),
            Msg::Close { host, session } => self.close_session(host, session),
            Msg::Upload {
                host,
                ticket,
                mime,
                bytes,
            } => self.upload(host, ticket, mime, &bytes),
            Msg::Fetch {
                host,
                ticket,
                hash,
                size,
            } => self.fetch(host, ticket, hash, size),
            Msg::FetchPatch {
                host,
                ticket,
                patch,
            } => self.fetch_patch(host, ticket, patch),
            Msg::ReadFile {
                host,
                ticket,
                source,
                around,
            } => self.read_file(host, ticket, source, around),
            Msg::CancelFetch(ticket) => self.cancel_fetch(ticket),
            Msg::Term(msg) => self.term(msg),
            Msg::Images(msg) => self.image_msg(msg),
            Msg::DialFailed {
                target,
                lifetime,
                failure,
            } => {
                if self.following(&target, lifetime) {
                    self.failures.insert(target, failure);
                    self.dirty_hosts();
                }
            }
            Msg::Linked {
                target,
                lifetime,
                address,
                host,
                linked,
                decide,
            } => {
                if self.following(&target, lifetime) {
                    self.linked(target, address, host, linked, decide);
                } else {
                    let _ = decide.send(Verdict::Drop);
                }
            }
            Msg::Unlinked { host, conn, why } => {
                if self.current(host, conn) {
                    self.unlinked(host, &why);
                }
            }
            Msg::Rtt { host, conn, rtt } => {
                if self.current(host, conn)
                    && let Some(h) = self.hosts.get_mut(&host)
                {
                    h.rtt = Some(rtt);
                    self.dirty_hosts();
                }
            }
            // Said on a link gone: not of the host as it is now.
            Msg::Down { host, conn, .. } if !self.current(host, conn) => {}
            Msg::Down { host, down, .. } => match down {
                Down::Control(frame) => self.control(host, *frame),
                Down::Live(frame) => self.live(host, frame),
                Down::Bulk(frame) => self.bulk(host, frame),
                Down::Term(frame) => self.term_down(host, frame),
            },
            Msg::Loaded(loaded) => self.loaded(loaded),

            Msg::Flush => self.flush(),
            Msg::Rewatch { host, session } => self.rewatch(host, session),
        }
    }

    // ------------------------------------------------------------ forgetting

    /// Adds an address to dial, once it is saved. One added already is
    /// no error.
    fn add_seed(&mut self, address: &str) -> Result<(), String> {
        if address.is_empty() {
            return Err("no address".to_owned());
        }
        if self.seeds.contains(address) {
            return Ok(());
        }
        self.store
            .add_seed(address, now())
            .map_err(|e| format!("saving {address}: {e}"))?;
        self.seeds.insert(address.to_owned());
        self.retarget();
        self.dirty_hosts();
        Ok(())
    }

    /// Forgets an address the user added, once that is saved. One not
    /// kept is no error.
    fn forget_seed(&mut self, address: &str) -> Result<(), String> {
        if !self.seeds.contains(address) {
            return Ok(());
        }
        self.store
            .remove_seed(address)
            .map_err(|e| format!("forgetting {address}: {e}"))?;
        self.seeds.remove(address);
        self.failures.remove(&Target::Seed(address.to_owned()));
        self.seeded.remove(address);
        self.retarget();
        self.dirty_hosts();
        Ok(())
    }

    /// Answers host edit `ticket`.
    fn edited(&self, ticket: u64, saved: Result<(), String>) {
        self.tell(Update::Edited {
            ticket,
            error: saved.err(),
        });
    }

    /// Forgets `host`: the addresses it was reached at, what the Tailnet
    /// said of it, its sessions, runs, terminals and approvals. The
    /// Tailnet is the truth: a host still on it comes back with the next
    /// host's word on it. So while another host is linked, which would say
    /// so at once, a linked host is not forgotten; the last one linked is,
    /// and its link closed. Nothing changes until the store has it, and
    /// then the app hears it once, as [`Update::HostForgotten`].
    fn forget_host(&mut self, host: DeviceId) -> Result<(), String> {
        let linked = |h: &Host| h.link.is_some();
        if self.hosts.get(&host).is_some_and(linked)
            && self.hosts.iter().any(|(id, h)| *id != host && linked(h))
        {
            return Err("another host is linked, and would name it again".to_owned());
        }
        // Every address it answered at, was said to be at, or was reached at.
        let mut addresses: Vec<String> = self
            .seeded
            .iter()
            .filter(|(_, h)| **h == host)
            .map(|(a, _)| a.clone())
            .collect();
        addresses.extend(
            self.known
                .get(&host)
                .into_iter()
                .flat_map(|p| p.addrs.clone()),
        );
        addresses.extend(self.hosts.get(&host).map(|h| h.address.clone()));
        addresses.retain(|a| !a.is_empty());
        let peers: Vec<KnownPeer> = self
            .known
            .values()
            .filter(|p| p.id != host)
            .cloned()
            .collect();
        self.store
            .forget_host(host, &peers, &addresses, now())
            .map_err(|e| format!("forgetting {host}: {e}"))?;
        self.drop_link(host, "forgotten");
        self.deleting.retain(|(h, _)| *h != host);
        self.failures.remove(&Target::Known(host));
        self.known.remove(&host);
        let sessions = self
            .hosts
            .remove(&host)
            .map_or_else(Vec::new, |h| h.sessions.into_keys().collect());
        for address in &addresses {
            self.seeds.remove(address);
            self.failures.remove(&Target::Seed(address.clone()));
            self.seeded.remove(address);
        }
        self.tell(Update::HostForgotten { host });
        self.host_forgotten(host, sessions);
        self.replace_approvals(host, Vec::new());
        self.retarget();
        self.dirty_hosts();
        Ok(())
    }

    // ------------------------------------------------------------ targets

    /// Dials every seed and every known host, and nothing else; a known
    /// host at every address it is said to be at, IPv4 first.
    fn retarget(&mut self) {
        let mut wanted: BTreeMap<Target, Vec<String>> = self
            .seeds
            .iter()
            .map(|seed| (Target::Seed(seed.clone()), vec![seed.clone()]))
            .collect();
        // One link per host: a host reached through an address the user
        // added is followed through that address alone.
        for peer in self.known.values() {
            if peer.role == PeerRole::Host
                && !peer.addrs.is_empty()
                && !peer.addrs.iter().any(|a| self.seeds.contains(a))
            {
                let mut addresses = peer.addrs.clone();
                addresses
                    .sort_by_key(|a| !a.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_ipv4()));
                wanted.insert(Target::Known(peer.id), addresses);
            }
        }
        let gone: Vec<Target> = self
            .targets
            .keys()
            .filter(|t| !wanted.contains_key(*t))
            .cloned()
            .collect();
        for target in gone {
            if let Some(follow) = self.targets.remove(&target) {
                follow.task.abort();
            }
            self.failures.remove(&target);
            if let Some(host) = self.reached.remove(&target) {
                self.drop_link(host, "no longer wanted");
                self.replace_approvals(host, Vec::new());
            }
        }
        for (target, addresses) in wanted {
            if let Some(follow) = self.targets.get(&target) {
                follow.addresses.send_if_modified(|was| {
                    let changed = *was != addresses;
                    *was = addresses;
                    changed
                });
                continue;
            }
            self.lifetimes += 1;
            let (send, addresses) = watch::channel(addresses);
            let task = tokio::spawn(link::follow(
                self.dialer.clone(),
                target.clone(),
                addresses,
                self.lifetimes,
                self.msgs.clone(),
            ));
            self.targets.insert(
                target,
                Follow {
                    task: task.abort_handle(),
                    lifetime: self.lifetimes,
                    addresses: send,
                },
            );
        }
    }

    /// Whether `lifetime` is the loop the engine keeps for `target`.
    fn following(&self, target: &Target, lifetime: u64) -> bool {
        self.targets
            .get(target)
            .is_some_and(|f| f.lifetime == lifetime)
    }

    /// Whether `conn` is `host`'s link now.
    fn current(&self, host: DeviceId, conn: u64) -> bool {
        self.hosts
            .get(&host)
            .is_some_and(|h| h.link.is_some() && h.conn == conn)
    }

    fn linked(
        &mut self,
        target: Target,
        address: String,
        host: DeviceId,
        linked: Linked,
        decide: oneshot::Sender<Verdict>,
    ) {
        // Who answers here is known now, whether this link stays or not: an
        // address is its host's from now on, kept across restarts.
        self.failures.remove(&target);
        if let Target::Seed(seed) = &target
            && self.seeded.insert(seed.clone(), host) != Some(host)
        {
            if let Err(e) = self.store.bind_seed(seed, host) {
                log(&format!("{seed} reached {host}: {e}"));
            }
            self.dirty_hosts();
        }
        if self.hosts.get(&host).is_some_and(|h| h.link.is_some()) {
            let (free, freed) = oneshot::channel();
            self.waiting.entry(host).or_default().push(free);
            let _ = decide.send(Verdict::Duplicate(freed));
            return;
        }
        self.conns += 1;
        if decide.send(Verdict::Keep(self.conns)).is_err() {
            return;
        }
        self.reached.insert(target, host);
        if self.pace.is_some() {
            (linked.pace)(self.pace);
        }
        let entry = self.hosts.entry(host).or_default();
        entry.address = address;
        entry.link = Some(linked);
        entry.conn = self.conns;
        entry.path = None;
        entry.rtt = None;
        self.relinked(host);
        self.dirty_hosts();
    }

    fn unlinked(&mut self, host: DeviceId, why: &str) {
        let Some(h) = self.hosts.get_mut(&host) else {
            return;
        };
        if h.link.take().is_none() {
            return;
        }
        log(&format!("{host} unlinked: {why}"));
        h.path = None;
        h.rtt = None;
        self.reached.retain(|_, reached| *reached != host);
        // What waited on this link is answered: it ended.
        let gone: Vec<(DeviceId, u32)> = self
            .pending
            .keys()
            .filter(|(h, _)| *h == host)
            .copied()
            .collect();
        self.cleanups.retain(|(h, _), _| *h != host);
        for key in gone {
            if let Some(ticket) = self.pending.remove(&key) {
                self.answer(
                    ticket,
                    Reply::Refused(Refusal::new(
                        Refused::LinkLost,
                        "the link to the host ended",
                    )),
                );
            }
        }
        // Its approvals stay: they still wait on the host, which says
        // which do when the link is back.
        self.sessions_unlinked(host);
        self.terms_unlinked(host);
        self.images_unlinked(host);
        for free in self.waiting.remove(&host).unwrap_or_default() {
            let _ = free.send(());
        }
        self.dirty_hosts();
    }

    /// Closes the link to `host`, if any.
    fn drop_link(&mut self, host: DeviceId, why: &str) {
        if let Some(link) = self.hosts.get(&host).and_then(|h| h.link.as_ref()) {
            (link.close)(CloseReason::Normal);
        }
        self.unlinked(host, why);
    }

    // ------------------------------------------------------------ Ch0

    fn link(&self, host: DeviceId) -> Option<&Linked> {
        self.hosts.get(&host).and_then(|h| h.link.as_ref())
    }

    /// Sends `body` to `host`, answered later under `ticket`; false when
    /// the host is not linked.
    fn request(&mut self, host: DeviceId, body: Request, ticket: u64) -> bool {
        let Some(id) = self.send_request(host, body) else {
            return false;
        };
        self.pending.insert((host, id), ticket);
        true
    }

    /// Sends `body` to `host`: the ID its answer comes under, or `None`
    /// when the host is not linked.
    fn send_request(&mut self, host: DeviceId, body: Request) -> Option<u32> {
        let id = self.next_request.wrapping_add(1).max(1);
        let sent = self
            .link(host)
            .is_some_and(|link| link.control.send(Control::Request { id, body }).is_ok());
        sent.then(|| {
            self.next_request = id;
            id
        })
    }

    fn answer(&self, ticket: u64, reply: Reply) {
        self.tell(Update::Answer { ticket, reply });
    }

    fn ask(&mut self, host: DeviceId, ticket: u64, ask: Ask) {
        let cleanup = match &ask {
            Ask::Delete { session, .. } => Some((*session, CleanupAsk::Delete)),
            Ask::RetryShellCleanup { session } => Some((*session, CleanupAsk::Retry)),
            _ => None,
        };
        if let Some((session, CleanupAsk::Delete)) = cleanup {
            // Kept before it is asked: however the link goes, how it ended
            // is looked up once it is back.
            if let Err(e) = self.store.intend_delete(host, session) {
                return self.answer(
                    ticket,
                    Reply::Refused(Refusal::other(format!(
                        "the delete could not be kept on this device, so it was not asked: {e}"
                    ))),
                );
            }
            self.deleting.insert((host, session));
        }
        let body = ask.request();
        if self.request(host, body, ticket) {
            if let Some(asked) = cleanup {
                self.cleanups.insert((host, self.next_request), asked);
            }
        } else {
            if let Some((session, CleanupAsk::Delete)) = cleanup {
                // Never sent: nothing to look up.
                self.delete_known(host, session);
            }
            self.answer(
                ticket,
                Reply::Refused(Refusal::new(
                    Refused::LinkLost,
                    format!("{host} is not linked"),
                )),
            );
        }
    }

    fn control(&mut self, host: DeviceId, frame: Control) {
        match frame {
            Control::Reply { id, body } => {
                let ticket = self.pending.remove(&(host, id));
                if let Some((session, asked)) = self.cleanups.remove(&(host, id)) {
                    self.cleanup_answered(host, (session, asked), &body);
                }
                if let Some(ticket) = ticket {
                    self.answer(ticket, body);
                }
            }
            Control::Notice(notice) => self.notice(host, notice),
            // A host asks a client nothing.
            Control::Request { .. } => self.drop_link(host, "it sent a request"),
        }
    }

    fn notice(&mut self, host: DeviceId, notice: Notice) {
        match notice {
            Notice::Welcome(welcome) => {
                if self.me != Some(welcome.you) {
                    self.me = Some(welcome.you);
                    self.dirty_hosts();
                }
                if let Some(h) = self.hosts.get_mut(&host)
                    && h.desktop != welcome.desktop
                {
                    h.desktop = welcome.desktop;
                    self.dirty_hosts();
                }
                self.welcome(host, welcome.label, welcome.hosts);
                self.ask_cleanups(host);
            }
            Notice::Path(path) => {
                if let Some(h) = self.hosts.get_mut(&host) {
                    h.path = Some(path);
                    self.dirty_hosts();
                }
            }
            Notice::Agents(agents) => {
                if let Some(h) = self.hosts.get_mut(&host) {
                    h.agents = agents;
                    self.dirty_hosts();
                }
            }
            Notice::Repos(repos) => {
                if let Some(h) = self.hosts.get_mut(&host) {
                    h.repos = repos;
                    self.dirty_hosts();
                }
            }
            Notice::Sessions { part, page, last } => {
                let all = self
                    .hosts
                    .get_mut(&host)
                    .and_then(|h| h.sessions_told.part(part, page, last));
                if let Some(all) = all {
                    self.sessions_listed(host, all);
                }
            }
            notice @ (Notice::Session(_) | Notice::SessionGone(_)) => {
                self.sessions_notice(host, notice);
            }
            Notice::Approvals(approvals) => self.replace_approvals(host, approvals),
            Notice::Approval(approval) => {
                // A host speaks only for its own sessions.
                if approval.host == host {
                    self.approvals.insert((host, approval.request_id), approval);
                    self.dirty_approvals();
                }
            }
            Notice::Cancel {
                host: of,
                request_id,
            } => {
                if of == host && self.approvals.remove(&(host, request_id)).is_some() {
                    self.dirty_approvals();
                }
            }
            Notice::Runs { part, page, last } => {
                let all = self
                    .hosts
                    .get_mut(&host)
                    .and_then(|h| h.runs_told.part(part, page, last));
                if let Some(all) = all {
                    self.runs_notice(host, RunsTold::All(all));
                }
            }
            Notice::Run(run) => self.runs_notice(host, RunsTold::One(run)),
            Notice::RunGone(run) => self.runs_notice(host, RunsTold::Gone(run)),
            // Between hosts only; Ready is for a client on the host's own
            // computer. A new session's shell shows in the host's
            // terminals, which the phone follows itself.
            Notice::ShellCleanup { session, cleanup } => {
                // The host has stopped trying: settled, or given up on
                // until the person asks again.
                if cleanup.phase == CleanupPhase::Settled {
                    self.delete_known(host, session);
                }
                self.tell(Update::ShellCleanup {
                    host,
                    session,
                    cleanup: Ok(cleanup),
                });
            }
            Notice::Withdraw { .. }
            | Notice::CancelWait { .. }
            | Notice::Ready
            | Notice::Companion { .. } => {}
        }
    }

    /// The host's parallel runs, all of them or one.
    fn runs_notice(&mut self, host: DeviceId, told: RunsTold) {
        let Some(h) = self.hosts.get_mut(&host) else {
            return;
        };
        let (upserted, removed) = match told {
            RunsTold::All(all) => {
                let now: BTreeMap<RunId, Run> = all.into_iter().map(|r| (r.run, r)).collect();
                let removed = h
                    .runs
                    .keys()
                    .filter(|r| !now.contains_key(r))
                    .copied()
                    .collect();
                let upserted = now
                    .values()
                    .filter(|r| h.runs.get(&r.run) != Some(*r))
                    .cloned()
                    .collect();
                h.runs = now;
                (upserted, removed)
            }
            RunsTold::One(run) => {
                h.runs.insert(run.run, run.clone());
                (vec![run], Vec::new())
            }
            RunsTold::Gone(run) => {
                h.runs.remove(&run);
                (Vec::new(), vec![run])
            }
        };
        if !upserted.is_empty() || !removed.is_empty() {
            self.tell(Update::Runs {
                host,
                upserted,
                removed,
            });
        }
    }

    /// Every session of the host, as its listing told them.
    fn sessions_listed(&mut self, host: DeviceId, all: Vec<HostSession>) {
        let Some(h) = self.hosts.get_mut(&host) else {
            return;
        };
        let now: BTreeMap<SessionId, HostSession> = all.into_iter().map(|s| (s.id, s)).collect();
        let removed: Vec<SessionId> = h
            .sessions
            .keys()
            .filter(|id| !now.contains_key(id))
            .copied()
            .collect();
        let upserted: Vec<HostSession> = now
            .values()
            .filter(|s| h.sessions.get(&s.id) != Some(*s))
            .cloned()
            .collect();
        let all = now.keys().copied().collect();
        h.sessions = now;
        self.sessions_told(host, all);
        if !upserted.is_empty() || !removed.is_empty() {
            self.tell(Update::Sessions {
                host,
                upserted,
                removed,
            });
        }
    }

    /// One of the host's sessions, changed or gone.
    fn sessions_notice(&mut self, host: DeviceId, notice: Notice) {
        match notice {
            Notice::Session(session) => {
                if let Some(h) = self.hosts.get_mut(&host) {
                    h.sessions.insert(session.id, session.clone());
                    self.session_changed(host, &session);
                    self.tell(Update::Sessions {
                        host,
                        upserted: vec![session],
                        removed: Vec::new(),
                    });
                }
            }
            Notice::SessionGone(session) => {
                if let Some(h) = self.hosts.get_mut(&host) {
                    h.sessions.remove(&session);
                }
                self.session_gone(host, session);
                self.tell(Update::Sessions {
                    host,
                    upserted: Vec::new(),
                    removed: vec![session],
                });
            }
            _ => {}
        }
    }

    /// A host's word on the Tailnet: remembered, and every host in it
    /// dialed.
    /// The answer from `host` to a delete, a lookup of how one ended, or
    /// a cleanup asked again. All its shells seen to, or the host saying
    /// it never deleted the session, the delete is let go; else it is
    /// looked up again once the link is back. A lookup's answer, nobody
    /// waiting for it, is told unless the host still tries on its own (it
    /// says how that ends).
    fn cleanup_answered(
        &mut self,
        host: DeviceId,
        (session, asked): (SessionId, CleanupAsk),
        body: &Reply,
    ) {
        match body {
            Reply::Deleted(cleanup) => {
                if cleanup.phase == CleanupPhase::Settled {
                    self.delete_known(host, session);
                }
                if asked == CleanupAsk::LookUp && cleanup.phase != CleanupPhase::InProgress {
                    self.tell(Update::ShellCleanup {
                        host,
                        session,
                        cleanup: Ok(cleanup.clone()),
                    });
                }
            }
            // The host refused the delete itself: nothing was deleted.
            Reply::Refused(_) if asked == CleanupAsk::Delete => self.delete_known(host, session),
            Reply::Refused(refusal)
                if asked == CleanupAsk::LookUp
                    && matches!(refusal.why, Refused::SessionLive | Refused::NoSuchSession) =>
            {
                self.delete_known(host, session);
                self.tell(Update::ShellCleanup {
                    host,
                    session,
                    cleanup: Err(refusal.clone()),
                });
            }
            // Not known yet: looked up again with the next link.
            _ => {}
        }
    }

    /// How deleting `session` on `host` ended is known: let go, here and
    /// in `hosts.db`. One that cannot be let go there is looked up again
    /// after the app restarts, which says the same.
    fn delete_known(&mut self, host: DeviceId, session: SessionId) {
        if !self.deleting.remove(&(host, session)) {
            return;
        }
        if let Err(e) = self.store.delete_known(host, session) {
            log(&format!(
                "a delete's end is known but could not be kept: {e}"
            ));
        }
    }

    /// `host` is linked again: how each delete asked of it ended, its
    /// answer not heard, is looked up; none is asked again.
    fn ask_cleanups(&mut self, host: DeviceId) {
        let asked: Vec<SessionId> = self
            .deleting
            .iter()
            .filter(|(h, _)| *h == host)
            .map(|(_, s)| *s)
            .filter(|s| {
                // One whose answer is still to come is not.
                !self
                    .cleanups
                    .iter()
                    .any(|((h, _), (session, _))| *h == host && session == s)
            })
            .collect();
        for session in asked {
            let Some(id) = self.send_request(host, Request::LookUpShellCleanup { session }) else {
                return;
            };
            self.cleanups
                .insert((host, id), (session, CleanupAsk::LookUp));
        }
    }

    fn welcome(&mut self, host: DeviceId, label: String, others: Vec<KnownPeer>) {
        let mut known: BTreeMap<DeviceId, KnownPeer> = others
            .into_iter()
            .filter(|p| p.role != PeerRole::Client && p.id != host)
            .map(|p| (p.id, p))
            .collect();
        // The host does not list itself: its addresses stay as known, or
        // as reached; its name is the one it gives.
        let mut me = self.known.get(&host).cloned().unwrap_or_else(|| KnownPeer {
            id: host,
            label: label.clone(),
            addrs: self
                .hosts
                .get(&host)
                .map_or_else(Vec::new, |h| vec![h.address.clone()]),
            role: PeerRole::Host,
        });
        me.label = label;
        known.insert(host, me);
        if known == self.known {
            return;
        }
        let peers: Vec<KnownPeer> = known.values().cloned().collect();
        if let Err(e) = self.store.replace_hosts(&peers, now()) {
            log(&format!("remembering the hosts: {e}"));
        }
        self.known = known;
        self.retarget();
        self.dirty_hosts();
    }

    // ------------------------------------------------------------ telling

    fn dirty_hosts(&mut self) {
        self.hosts_dirty = true;
        self.schedule_flush();
    }

    /// What waits on `host` is `approvals` now; a host speaks only for
    /// its own sessions.
    fn replace_approvals(&mut self, host: DeviceId, approvals: Vec<PendingApproval>) {
        let fresh: BTreeMap<_, _> = approvals
            .into_iter()
            .filter(|a| a.host == host)
            .map(|a| ((host, a.request_id), a))
            .collect();
        let old: BTreeMap<_, _> = self
            .approvals
            .extract_if(.., |(h, _), _| *h == host)
            .collect();
        if fresh != old {
            self.dirty_approvals();
        }
        self.approvals.extend(fresh);
    }

    fn dirty_approvals(&mut self) {
        self.approvals_dirty = true;
        self.schedule_flush();
    }

    fn schedule_flush(&mut self) {
        if self.flushing {
            return;
        }
        self.flushing = true;
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            tokio::time::sleep(FLUSH_EVERY).await;
            let _ = msgs.send(Msg::Flush);
        });
    }

    fn flush(&mut self) {
        self.flushing = false;
        if std::mem::take(&mut self.hosts_dirty) {
            self.tell(self.hosts_update());
        }
        if std::mem::take(&mut self.approvals_dirty) {
            self.tell(Update::Approvals(
                self.approvals.values().cloned().collect(),
            ));
        }
        self.flush_sessions();
        self.flush_screens();
    }

    fn hosts_update(&self) -> Update {
        let mut hosts: BTreeMap<DeviceId, HostState> = BTreeMap::new();
        for peer in self.known.values().filter(|p| p.role == PeerRole::Host) {
            hosts.insert(
                peer.id,
                HostState {
                    id: peer.id,
                    label: peer.label.clone(),
                    address: peer.addrs.first().cloned().unwrap_or_default(),
                    linked: false,
                    path: None,
                    rtt: None,
                    agents: Vec::new(),
                    repos: Vec::new(),
                    desktop: false,
                    problem: None,
                },
            );
        }
        for (id, h) in &self.hosts {
            let state = hosts.entry(*id).or_insert_with(|| HostState {
                id: *id,
                label: h.label.clone().unwrap_or_else(|| id.to_string()),
                address: h.address.clone(),
                linked: false,
                path: None,
                rtt: None,
                agents: Vec::new(),
                repos: Vec::new(),
                desktop: false,
                problem: None,
            });
            if h.link.is_some() {
                state.address.clone_from(&h.address);
                state.linked = true;
                state.path.clone_from(&h.path);
                state.rtt = h.rtt;
            }
            state.agents.clone_from(&h.agents);
            state.repos.clone_from(&h.repos);
            state.desktop = h.desktop;
        }
        let reached: BTreeSet<&String> = self
            .reached
            .keys()
            .filter_map(|t| match t {
                Target::Seed(address) => Some(address),
                Target::Known(_) => None,
            })
            .collect();
        // A host not linked says why its addresses were last not reached:
        // a build that speaks another protocol before anything else.
        for state in hosts.values_mut().filter(|s| !s.linked) {
            let id = state.id;
            let mut problems = self.failures.iter().filter_map(|(target, failure)| {
                let of = match target {
                    Target::Known(known) => *known == id,
                    Target::Seed(address) => self.seeded.get(address) == Some(&id),
                };
                of.then_some(failure)
            });
            state.problem = problems
                .clone()
                .find(|f| matches!(f, DialFailure::VersionMismatch { .. }))
                .or_else(|| problems.next())
                .cloned();
        }
        let unreached = self
            .seeds
            .iter()
            .filter(|s| !reached.contains(s))
            .filter(|s| !self.seeded.get(*s).is_some_and(|id| hosts.contains_key(id)))
            .map(|address| Unreached {
                address: address.clone(),
                problem: self.failures.get(&Target::Seed(address.clone())).cloned(),
            })
            .collect();
        Update::Hosts {
            hosts: hosts.into_values().collect(),
            unreached,
            me: self.me,
        }
    }
}

pub(crate) fn log(message: &str) {
    #[expect(clippy::print_stderr, reason = "the core's only diagnostic channel")]
    {
        eprintln!("collie-core: {message}");
    }
}
