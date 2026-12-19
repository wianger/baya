//! The daemon's core (design §6–7): it finds the host's workers and stays
//! connected to them, arbitrates their coordination, and carries out the
//! session primitives their agents call.
//!
//! - A scan of the presence locks tells the living from the dead. Every
//!   live worker is subscribed to as its arbiter; nothing here owns a
//!   worker's lifetime, and collied can die and come back at any time.
//! - What workers hold is persisted in `index.db` before `Held` goes out.
//!   After a start, nothing is granted until every worker alive at the
//!   first scan has reported what it holds, or 5 s have passed: a worker
//!   that has not answered by then is Unresponsive, its holdings stay
//!   frozen, and it is probed with a growing delay until it answers again
//!   or dies. collied never ends a worker.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

mod approvals;
pub(crate) mod changes;
mod clients;
mod close;
mod companions;
mod deadlocks;
mod files;
mod front;
mod hosts;
mod locals;
use locals::Reserved;
mod runs;
mod sessions;

pub use hosts::{Dialing, Net};

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use core_ports::{
    CloseReason, EventStore as _, IndexStore as _, PortError, PortResult, Transport,
    WorkerEndpoint, WorkerIpc,
};
use core_schema::collab::{SessionRef, SessionRequest, SpawnBudget, Workspace};
use core_schema::control::{KnownPeer, PathKind, PendingApproval, Reply, Request};
use core_schema::event::{Event, Persisted};
use core_schema::hex::{hex, unhex};
use core_schema::ids::{DeviceId, PromptId, RunId, SessionId, UnixMillis};
use core_schema::run::RunMember;
use core_schema::worker::{CoordOutcome, CoordRequest, ResourceRequest, WorkerRequest};
use ipc_local::presence::{self, Found, RootLock};
use store_sqlite::{Access, SqliteEventStore, SqliteIndexStore, SqliteRecords, StoreRoot};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::arbiter::{Answer, Arbiter, Change, Ticket};
use crate::collab::{self, Until};
use crate::launch::{self, Launch, Plan};
use crate::link::{self, Heard, Link};
use collie_config::Config;
pub use hosts::PROBE_HOP;

/// How long the first scan's workers have to report what they hold.
pub const BARRIER: Duration = Duration::from_secs(5);
/// The first and the longest delay between probes of an unresponsive
/// worker.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// Sessions of one collaboration tree alive on a host at once.
pub const TREE_QUOTA: usize = 8;
/// How long a spawned worker has to come up, as the service runs.
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);
/// How often to look for a spawned worker while one is coming up.
const LAUNCH_SCAN: Duration = Duration::from_millis(100);
/// How often unreferenced blobs are collected, and how old one must be:
/// a worker stores a blob before it writes the event that references it.
const GC_EVERY: Duration = Duration::from_hours(1);
const GC_GRACE: Duration = Duration::from_mins(15);
/// How often waits are looked over for one due a background probe.
const REPROBE_TICK: Duration = Duration::from_secs(1);

/// What the daemon saw happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// Connected and arbitrating, at first or again.
    Live(SessionId),
    /// The worker died; its leftovers are cleaned up and its session can be
    /// resumed.
    Dead(SessionId),
    /// The connection ended.
    Lost {
        session: SessionId,
        why: String,
    },
    /// The worker holds its lock but does not answer; what it holds stays
    /// held.
    Unresponsive {
        session: SessionId,
        holding: Vec<String>,
    },
    Warning(String),
    /// The host is on the Tailnet as `name`, reachable at these addresses.
    Online {
        name: String,
        addrs: Vec<std::net::SocketAddr>,
    },
    /// Another program holds the host's port; it is tried again.
    PortTaken(u16),
    /// The host is off the network until collied starts again.
    Offline(String),
}

/// A session's setup ended.
#[derive(Debug)]
pub(crate) struct SetUpEnded {
    pub(crate) session: SessionId,
    /// Which setup: one older than the session's last says nothing.
    pub(crate) setup: u64,
    /// Why it failed, if it did.
    pub(crate) failed: Option<String>,
}

/// A create asked again, reconciled with what its session is.
#[derive(Debug)]
pub(crate) struct Reconciled {
    pub(crate) session: SessionId,
    /// The client's request: its peer and ID.
    pub(crate) asked: (u64, u32),
    pub(crate) reply: Reply,
    /// The session's setup, as it now stands, if this changed it.
    pub(crate) set_up: Option<SetUp>,
}

/// A create asked again, waiting its turn: the client's request, and it.
type AskedAgain = ((u64, u32), core_schema::control::NewSession);

/// How a session's setup (its mode, its first prompt) ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SetUp {
    Done,
    Failed(String),
}

/// Where the daemon keeps its state and how often it looks.
#[derive(Clone, Debug)]
pub struct Settings {
    /// This host's ID on the network.
    pub host: DeviceId,
    pub root: PathBuf,
    pub scan_every: Duration,
    /// The acp-worker program spawned sessions run in.
    pub worker: PathBuf,
    /// How long a worker launched has to come up before it is given up on
    /// and stopped: [`LAUNCH_TIMEOUT`].
    pub launch_timeout: Duration,
}

/// A session as collied knows it: what its log says it was started as.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Member {
    agent: String,
    workspace: Workspace,
    parent: Option<SessionRef>,
    budget: Option<SpawnBudget>,
    run: Option<RunMember>,
}

impl From<core_ports::SessionEntry> for Member {
    fn from(e: core_ports::SessionEntry) -> Self {
        Self {
            agent: e.agent,
            workspace: e.workspace,
            parent: e.parent,
            budget: e.budget,
            run: e.run,
        }
    }
}

impl Member {
    fn from_origin(origin: &core_ports::SessionOrigin) -> Self {
        Self {
            agent: origin.agent.clone(),
            workspace: origin.workspace.clone(),
            parent: origin.parent,
            budget: origin.budget,
            run: origin.run,
        }
    }
}

/// The longest pause between tries of a read of what a session waits on.
const PENDING_PAUSE_MAX: Duration = Duration::from_secs(5);

struct Conn {
    generation: u64,
    task: AbortHandle,
    link: Option<Link>,
    /// It has reported what it holds.
    heard: bool,
    /// Status asks made of it, and the last whose answer was taken: an
    /// answer behind it is stale.
    statuses: (u64, u64),
    /// The read of what its session waits on, while it runs.
    reading: Option<AbortHandle>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(reading) = &self.reading {
            reading.abort();
        }
    }
}

struct Retry {
    at: Instant,
    delay: Duration,
}

struct Wait {
    /// The session that waits, here or on the host that asked.
    caller: SessionRef,
    target: SessionId,
    until: Until,
    wake_on_blocked: bool,
}

/// Where the answer to a session primitive goes: the worker of one of
/// this host's sessions, a host's request, a client's request to start
/// or resume a session, or a run's member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum To {
    Worker(Ticket),
    /// A host's request: `id` its call on that link, `asked` its own
    /// number for it.
    Peer {
        peer: u64,
        id: u32,
        asked: u64,
    },
    Client {
        peer: u64,
        id: u32,
        resume: bool,
    },
    /// A member of one of the host's runs.
    Run {
        run: RunId,
        ordinal: u8,
    },
}

/// Where a starting worker works: a workspace to make, or the one a dead
/// session had.
#[derive(Clone, Debug)]
enum Where {
    Plan(Plan),
    Ready(Workspace),
}

impl To {
    fn is_from(&self, session: SessionId) -> bool {
        matches!(self, Self::Worker(t) if t.session == session)
    }
}

/// How long `request` may wait, if it waits at most a limit.
fn limit_of(request: &CoordRequest) -> Option<core_schema::collab::WaitLimit> {
    match request {
        CoordRequest::Resource(
            ResourceRequest::Wait { limit, .. } | ResourceRequest::Listen { limit, .. },
        )
        | CoordRequest::Session(SessionRequest::Wait { limit, .. }) => *limit,
        _ => None,
    }
}

/// A wait forwarded to `host`, which knows it by the number `asked`.
#[derive(Clone, Copy, Debug)]
struct Forward {
    host: DeviceId,
    asked: u64,
}

/// Where the look over the workers' presence files stands: one at a time,
/// another asked for meanwhile follows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scan {
    Idle,
    Running,
    Again,
}

/// When a wait's limit runs out, and the timer that says so.
struct Deadline {
    at: Instant,
    timer: AbortHandle,
}

/// What to carry on with once probes come back clear.
#[derive(Clone, Debug)]
enum Then {
    Resource(Ticket, ResourceRequest),
    Session(Ticket, SessionRequest),
}

impl Then {
    fn ticket(&self) -> Ticket {
        match self {
            Self::Resource(t, _) | Self::Session(t, _) => *t,
        }
    }
}

struct Spawning {
    to: To,
    /// Who asked for it.
    caller: SessionRef,
    prompt: Vec<core_schema::prompt::Part>,
    mode: Option<collab::Mode>,
    prompt_id: PromptId,
    root: SessionRef,
    deadline: Instant,
    /// Whether it gets its companion shell once it runs.
    shell: companions::ShellPlan,
    attempt: Attempt,
}

/// One launch of a worker: which it is, what it works in or reads, and,
/// once it is given up on, why. Given up on, it is stopped and stays
/// reserved until its job reports, so that nothing else starts on the
/// session or removes what it works in meanwhile.
#[derive(Debug, Default)]
struct Attempt {
    number: u64,
    /// The paths it works in or reads: a snapshot is not removed under it.
    uses: Vec<PathBuf>,
    /// Stops its worker, once there is one.
    stop: Option<oneshot::Sender<()>>,
    /// Given up on, and why.
    abandoned: Option<String>,
}

enum Msg {
    Heard {
        session: SessionId,
        generation: u64,
        heard: Heard,
    },
    Ended {
        session: SessionId,
        generation: u64,
        why: String,
    },
    Origin {
        session: SessionId,
        generation: u64,
        origin: core_ports::SessionOrigin,
    },
    /// Something happened to one of the runs.
    Run(RunId, Box<runs::RunEvent>),
    Launched {
        session: SessionId,
        attempt: u64,
        result: Result<(), String>,
    },
    Exited {
        session: SessionId,
        attempt: u64,
        status: String,
    },
    Answer {
        to: To,
        caller: SessionRef,
        outcome: CoordOutcome,
        /// What a prompt of the caller's reached in this session.
        delivered: Option<(SessionId, core_ports::Reached)>,
    },
    WaitChecked {
        to: To,
        checked: collab::Checked,
    },
    /// Check this wait again: its last check could not read its target.
    Recheck(To),
    /// The probes before `then` came back: the cycle one found, if any.
    Chased {
        then: Then,
        cycle: Option<Vec<SessionRef>>,
    },
    /// What a look over the workers' presence files found.
    Scanned(Result<Vec<Found>, String>),
    /// A wait's limit ran out.
    Expired {
        to: To,
    },
    /// Another host's answer to a primitive forwarded there; `wait` is
    /// the edge it held in this host's graph.
    Forwarded {
        to: To,
        wait: Option<Ticket>,
        reply: Reply,
    },
    DialFailed {
        host: DeviceId,
        why: String,
    },
    /// The devices of the network in a Collie role, and how each is
    /// reached.
    Roster {
        peers: Vec<KnownPeer>,
        paths: BTreeMap<DeviceId, PathKind>,
    },
    Peer {
        id: u64,
        event: front::PeerEvent,
    },
    /// The answer to a peer's request, worked out on a task.
    Replied {
        peer: u64,
        id: u32,
        reply: Reply,
    },
    /// The approvals a session's log shows waiting, as read for the
    /// worker connection `generation`.
    Pending {
        session: SessionId,
        generation: u64,
        approvals: Vec<PendingApproval>,
    },
    /// The host is on the network as `label`: other hosts are dialed
    /// through `net`.
    Joined {
        label: String,
        net: Arc<dyn Net>,
    },
    /// Changes to the Inbox have settled: the clients hear of them.
    FlushInbox,
    /// The background probes of `ticket`'s wait came back; `known`: this
    /// host's waits when they went out.
    Reprobed {
        ticket: Ticket,
        known: BTreeSet<Ticket>,
        cycle: Option<Vec<SessionRef>>,
    },
    /// An update of a session's index finished.
    Indexed(SessionId),
    /// What a client asks to import was found.
    ImportFound(Box<clients::ImportFound>),
    /// A client's import ended.
    Imported(Box<clients::ImportEnded>),
    /// What a deleted session's cleanup sent itself.
    Cleanup(companions::CleanupMsg),
    /// A session's first turn is set up, or failed to be.
    SetUp(SetUpEnded),
    /// A create asked again was reconciled with what the session is.
    Reconciled(Box<Reconciled>),
    /// Landing or discarding a session ended, having written these.
    Closing {
        session: SessionId,
        wrote: Vec<Persisted>,
    },
    /// A client on this computer connected, said something or went.
    Local {
        id: u64,
        event: locals::LocalEvent,
    },
    /// Renaming a session ended, having written these in its log.
    Renamed {
        session: SessionId,
        wrote: Vec<Persisted>,
    },
    /// A session's shell operation `generation` came out as `outcome`.
    Shell {
        session: SessionId,
        generation: u64,
        outcome: core_schema::control::ShellOutcome,
    },
    /// A wait checked before it is one (see [`Daemon::prechecked`]).
    Prechecked {
        ticket: Ticket,
        request: Box<SessionRequest>,
        checked: collab::Checked,
    },
    /// Where a session stands, as its worker on connection `generation`
    /// answered ask number `asked` of that connection.
    Status {
        session: SessionId,
        generation: u64,
        asked: u64,
        status: core_schema::worker::SessionStatus,
    },
}

/// Hands the daemon its peers' connections; made by [`Daemon::peers`].
#[derive(Clone)]
pub struct Handle {
    msgs: mpsc::UnboundedSender<Msg>,
    next_peer: Arc<AtomicU64>,
    /// Serves clients' links past Ch0.
    front: Option<crate::front::Serve>,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handle")
            .field("front", &self.front.is_some())
            .finish_non_exhaustive()
    }
}

impl Handle {
    /// The host is on the network, where it is called `label`; `net`
    /// dials other hosts from now on. Said again when the name changes.
    pub fn joined(&self, label: String, net: Arc<dyn Net>) {
        let _ = self.msgs.send(Msg::Joined { label, net });
    }

    /// The devices of the network in a Collie role, and the paths to them.
    pub fn roster(&self, peers: Vec<KnownPeer>, paths: BTreeMap<DeviceId, PathKind>) {
        let _ = self.msgs.send(Msg::Roster { peers, paths });
    }

    /// Clients' links are served past Ch0 by `front`.
    #[must_use]
    pub fn with_front(mut self, front: crate::front::Serve) -> Self {
        self.front = Some(front);
        self
    }

    /// Serves a client on this computer, its Hello exchanged, until it
    /// ends: lifecycle requests only, on its one stream.
    pub fn serve_local<S: core_ports::SplitDuplex + 'static>(&self, stream: S) {
        let id = self.next_peer.fetch_add(1, Ordering::Relaxed);
        let (tx, outbox) = mpsc::unbounded_channel();
        let msgs = self.msgs.clone();
        let _ = msgs.send(Msg::Local {
            id,
            event: locals::LocalEvent::Connected(tx),
        });
        tokio::spawn(async move {
            let frames = msgs.clone();
            let ended = front::pump_stream(stream, outbox, move |frame| {
                let _ = frames.send(Msg::Local {
                    id,
                    event: locals::LocalEvent::Frame(Box::new(frame)),
                });
            })
            .await;
            let why = match ended {
                Ok(()) => "closed".to_owned(),
                Err(e) => e.to_string(),
            };
            let _ = msgs.send(Msg::Local {
                id,
                event: locals::LocalEvent::Gone(why),
            });
        });
    }

    /// Serves a verified peer's link until it ends: Ch0 here, a client's
    /// other channels by the front. The link closes when the daemon lets
    /// go of the peer.
    pub fn serve<T: Transport + 'static>(&self, transport: T, peer: KnownPeer) {
        let transport = Arc::new(transport);
        if peer.role == core_schema::control::PeerRole::Client
            && let Some(front) = &self.front
        {
            match client_link(&transport, peer.id) {
                Ok(link) => front(link),
                Err(e) => log(&format!("serving {}: {e}", peer.id)),
            }
        }
        let id = self.next_peer.fetch_add(1, Ordering::Relaxed);
        let (tx, outbox) = mpsc::unbounded_channel();
        let msgs = self.msgs.clone();
        let _ = msgs.send(Msg::Peer {
            id,
            event: front::PeerEvent::Connected { peer, tx },
        });
        tokio::spawn(async move {
            let frames = msgs.clone();
            let ended = front::pump(&*transport, outbox, move |frame| {
                let _ = frames.send(Msg::Peer {
                    id,
                    event: front::PeerEvent::Frame(Box::new(frame)),
                });
            })
            .await;
            transport.close(CloseReason::Normal);
            let why = match ended {
                Ok(()) => "closed".to_owned(),
                Err(e) => e.to_string(),
            };
            let _ = msgs.send(Msg::Peer {
                id,
                event: front::PeerEvent::Gone(why),
            });
        });
    }
}

/// A client's Ch1, Ch2 and Bulk as pipes for the front.
fn client_link<T: Transport + 'static>(
    transport: &Arc<T>,
    device: DeviceId,
) -> PortResult<crate::front::ClientLink> {
    use core_ports::Channel;
    let close = {
        let transport = transport.clone();
        Box::new(move |reason| transport.close(reason))
    };
    let pipe = |channel| {
        let stream = transport.take(channel)?;
        let transport = transport.clone();
        let refused = move || transport.close(CloseReason::Protocol);
        Ok::<_, PortError>(pipe(stream, refused))
    };
    Ok(crate::front::ClientLink {
        device,
        live: pipe(Channel::Live)?,
        terminal: pipe(Channel::Terminal)?,
        bulk: pipe(Channel::Bulk)?,
        close,
    })
}

/// Carries a stream's frames through a [`Pipe`](crate::front::Pipe) each
/// way, until either side ends. A frame the link will not carry ends the
/// whole link (`refused`), rather than this stream alone, unseen: the
/// client is linked afresh and what waited on the stream fails.
fn pipe<S: core_ports::SplitDuplex + 'static>(
    stream: S,
    refused: impl FnOnce() + Send + 'static,
) -> crate::front::Pipe {
    use core_ports::{FrameSink as _, FrameSource as _};
    let (mut sink, mut source) = stream.split();
    let (tx, mut outbound) = mpsc::channel::<Vec<u8>>(crate::front::PIPE_DEPTH);
    let (inbound, rx) = mpsc::channel(crate::front::PIPE_DEPTH);
    tokio::spawn(async move {
        while let Some(frame) = outbound.recv().await {
            match sink.send(frame).await {
                Ok(()) => {}
                Err(PortError::Closed) => return,
                Err(e) => {
                    log(&format!("a frame the link would not carry: {e}"));
                    return refused();
                }
            }
        }
        let _ = sink.finish().await;
    });
    tokio::spawn(async move {
        while let Ok(Some(frame)) = source.recv().await {
            if inbound.send(frame).await.is_err() {
                return;
            }
        }
    });
    crate::front::Pipe { tx, rx }
}

/// The pieces the daemon runs on, made by [`open`].
#[expect(
    missing_debug_implementations,
    reason = "holds channels and tasks; nothing to show"
)]
pub struct Daemon<I> {
    /// The data directory is this daemon's alone while it runs.
    _held: RootLock,
    ipc: I,
    host: DeviceId,
    /// What the network calls this host, once it is on it.
    label: Option<String>,
    peers: BTreeMap<u64, front::PeerConn>,
    /// The devices of the network in a Collie role, this host left out.
    roster: BTreeMap<DeviceId, KnownPeer>,
    /// How the network reaches each of them.
    paths: BTreeMap<DeviceId, PathKind>,
    /// The repository aliases each connected host announced.
    repos: BTreeMap<DeviceId, Vec<String>>,
    /// A connection with each host connected.
    hosts: BTreeMap<DeviceId, u64>,
    /// Calls to hosts waiting for their reply, by request ID.
    calls: BTreeMap<u32, (u64, oneshot::Sender<Reply>)>,
    next_call: u32,
    /// Calls waiting for a host to be dialed.
    queued: BTreeMap<DeviceId, Vec<(Request, oneshot::Sender<Reply>)>>,
    next_peer: Arc<AtomicU64>,
    /// Set once the host is on the network.
    net: Option<Arc<dyn Net>>,
    /// Approvals waiting for a decision, as the devices are shown them.
    approvals: approvals::Approvals,
    root: StoreRoot,
    workers_dir: PathBuf,
    config: Config,
    index: Arc<SqliteIndexStore>,
    /// `index.db` was created empty at this start: claims recorded before
    /// it was lost are unknown.
    index_fresh: bool,
    arbiter: Arbiter,
    conns: BTreeMap<SessionId, Conn>,
    generation: u64,
    unresponsive: BTreeMap<SessionId, Retry>,
    dead: BTreeSet<SessionId>,
    scanned: bool,
    /// Live at the first scan and not yet heard from.
    barrier: Option<(BTreeSet<SessionId>, Instant)>,
    members: BTreeMap<SessionId, Member>,
    waits: BTreeMap<To, Wait>,
    /// This host's agents' session waits forwarded to other hosts and not
    /// answered yet, with the asking worker's connection.
    /// Waits forwarded to other hosts.
    forwards: BTreeMap<Ticket, Forward>,
    /// When each wait with a limit ends, armed as it was received: an
    /// agent's here, whatever it waits on and however long admitting it
    /// takes, or another host's for a session here.
    deadlines: BTreeMap<To, Deadline>,
    next_asked: u64,
    /// This host's waits whose chains leave it, and when each is probed
    /// again.
    reprobes: BTreeMap<Ticket, deadlocks::Reprobe>,
    /// What each caller's last prompt reached in each target.
    delivered: BTreeMap<(SessionRef, SessionId), core_ports::Reached>,
    /// Waits being checked before they are waits.
    prechecking: BTreeSet<Ticket>,
    /// Where the look over the presence files stands.
    scan: Scan,
    spawning: BTreeMap<SessionId, Spawning>,
    /// The last launch attempt numbered.
    attempts: u64,
    /// Workers found holding their session that have not said where they
    /// listen yet: one started before this host did, or by another.
    found_starting: BTreeSet<SessionId>,
    /// Sessions up whose first turn is being set up (the agent ready, its
    /// mode, its first prompt): starting still, so a Create asked again
    /// never races it.
    setting_up: BTreeMap<SessionId, u64>,
    /// Setups begun, numbering each.
    setups: u64,
    /// How each session's last setup ended, this run: what a promptless
    /// create asked again is told.
    set_up: BTreeMap<SessionId, SetUp>,
    /// Creates asked again being reconciled, one per session at a time:
    /// those asked meanwhile wait their turn.
    reconciling: BTreeMap<SessionId, std::collections::VecDeque<AskedAgain>>,
    /// What `records.db` keeps: the parallel runs, deleted sessions' shell
    /// cleanups.
    runs: BTreeMap<RunId, runs::Running>,
    /// Runs asked for whose base is being resolved.
    resolving: BTreeMap<RunId, runs::Resolving>,
    records: Arc<SqliteRecords>,
    /// Each root's files, as pickers find them.
    finder: Arc<host_files::Finder>,
    /// What the Inbox shows of each session beyond its origin.
    rows: BTreeMap<SessionId, clients::Row>,
    /// What the clients were last told of each session, by a notice of
    /// its own.
    sent: BTreeMap<SessionId, core_schema::control::HostSession>,
    /// Sessions some client heard of in its greeting, and not since by a
    /// notice: told when they go, as those in `sent` are.
    greeted: BTreeSet<SessionId>,
    /// Sessions changed since the clients last heard.
    dirty: BTreeSet<SessionId>,
    /// Sessions whose index is being updated, and whether it must be
    /// again once that is done.
    indexing: BTreeMap<SessionId, clients::Indexing>,
    /// Sessions deleted here, as `records.db` keeps them for good, and
    /// those whose deletion could not be settled at the start: none is
    /// indexed or made again.
    /// (IDs are never reused).
    deleted: BTreeSet<SessionId>,
    /// The agent sessions being imported, as `(agent, agent session)`:
    /// one import of each at a time.
    importing: BTreeSet<(String, String)>,
    /// The sessions imports made while this daemon runs, by the agent's
    /// session: found even when indexing one failed (the index is rebuilt
    /// from the logs at the next start).
    imported: BTreeMap<(String, String), SessionId>,
    /// Imports admitted that are not sessions yet: where each will work,
    /// reserved against a land or discard from admission until its session
    /// is a member, or the import fails.
    admitted: BTreeMap<SessionId, Vec<PathBuf>>,
    /// The sessions being landed, discarded or renamed by a one-shot
    /// worker: nothing else of them runs meanwhile.
    reserved: BTreeMap<SessionId, Reserved>,
    /// The worktrees being landed or discarded: no launch works in one.
    closing_dirs: Arc<std::sync::Mutex<BTreeMap<SessionId, PathBuf>>>,
    /// Clients on this computer.
    locals: locals::Locals,
    /// Companion shells: the runtime's part, and what is under way.
    companions: companions::Companions,
    /// A flush of the Inbox is on its way.
    flushing: bool,
    /// A blob collection is running.
    collecting: Arc<std::sync::atomic::AtomicBool>,
    msgs: mpsc::UnboundedSender<Msg>,
    inbox: mpsc::UnboundedReceiver<Msg>,
    reports: mpsc::UnboundedSender<Report>,
    settings: Settings,
    /// The remote desktop, on a host that has one.
    screen: Option<crate::screen::Screens>,
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the OS provides randomness");
    bytes
}

/// Where [`log`] writes, once the program has said: the file `--log`
/// names. Until then, and without one, it is stderr.
static LOG: std::sync::OnceLock<Sink> = std::sync::OnceLock::new();

type Sink = Box<dyn Fn(&str) + Send + Sync>;

/// Sends what the daemon notes from now on to `sink`; a second call is
/// ignored.
pub fn log_to(sink: impl Fn(&str) + Send + Sync + 'static) {
    let _ = LOG.set(Box::new(sink));
}

/// Notes something the daemon could not do, which no report covers.
#[expect(clippy::print_stderr, reason = "stderr is the log without a file")]
pub(crate) fn log(message: &str) {
    match LOG.get() {
        Some(sink) => sink(message),
        None => eprintln!("collied: {message}"),
    }
}

/// Whether work in `uses` may begin: refused if a worktree being landed
/// or discarded holds any of them, or if that cannot be told.
///
/// Called once what is to begin is reserved where a close sees it: a close
/// begun before is in `closing`, one begun after finds the reservation.
fn admit(
    closing: &std::sync::Mutex<BTreeMap<SessionId, PathBuf>>,
    uses: &[PathBuf],
) -> Result<(), String> {
    let closing: Vec<PathBuf> = closing
        .lock()
        .expect("closing dirs")
        .values()
        .cloned()
        .collect();
    let uses: Vec<((), PathBuf)> = uses.iter().map(|p| ((), p.clone())).collect();
    for dir in &closing {
        if !collie_config::inside(dir, &uses)?.is_empty() {
            return Err("it would work in a worktree being landed or discarded".to_owned());
        }
    }
    Ok(())
}

/// [`admit`], and every folder still there: a snapshot deleted since an
/// import listed it is gone, and its reservation with it.
fn admit_present(
    closing: &std::sync::Mutex<BTreeMap<SessionId, PathBuf>>,
    uses: &[PathBuf],
) -> Result<(), String> {
    admit(closing, uses)?;
    match uses.iter().find(|dir| !dir.is_dir()) {
        Some(gone) => Err(format!("{} is no longer there", gone.display())),
        None => Ok(()),
    }
}

/// The deletions `records.db` kept, settled: one intended whose log is
/// still there never happened, and is taken back; one whose log is gone
/// happened, and is kept for good. One whose log cannot be looked at stays
/// intended, to be settled at the next start, its ID refused meanwhile.
/// The IDs no session may be made under.
async fn recovered_deletions(
    root: &StoreRoot,
    records: &SqliteRecords,
) -> Result<BTreeSet<SessionId>, String> {
    let mut deleted = BTreeSet::new();
    for (session, state) in records.deletions().await.map_err(|e| e.to_string())? {
        if state == store_sqlite::Deletion::Committed {
            deleted.insert(session);
            continue;
        }
        match std::fs::symlink_metadata(root.session_path(session)) {
            Ok(_) => records
                .cancel_deletion(session)
                .await
                .map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                records
                    .commit_deletion(session)
                    .await
                    .map_err(|e| e.to_string())?;
                deleted.insert(session);
            }
            Err(e) => {
                log(&format!(
                    "whether {} was deleted is settled at the next start: {e}",
                    hex(&session.0)
                ));
                deleted.insert(session);
            }
        }
    }
    Ok(deleted)
}

/// The shell cleanups `records.db` kept: one whose session is still here
/// was written for a delete that never happened, and goes; one settled
/// longer ago than [`CLEANUP_KEPT`] goes too.
async fn recovered_cleanups(
    records: &SqliteRecords,
    here: impl Fn(SessionId) -> bool,
) -> Result<Vec<core_schema::cleanup::KeptCleanup>, String> {
    let now = UnixMillis(front::now_ms());
    let mut kept = Vec::new();
    for cleanup in records.cleanups().await.map_err(|e| e.to_string())? {
        let old = cleanup.settled() && companions::settled_long_ago(&cleanup, now, CLEANUP_KEPT);
        if here(cleanup.session) || old {
            records
                .remove_cleanup(cleanup.session)
                .await
                .map_err(|e| e.to_string())?;
        } else {
            kept.push(cleanup);
        }
    }
    Ok(kept)
}

/// How long what came of a deleted session's shells is kept, once settled.
const CLEANUP_KEPT: Duration = Duration::from_hours(30 * 24);
/// How often cleanups settled long ago are forgotten.
const PRUNE_EVERY: Duration = Duration::from_hours(1);

/// The arbiter, holding what the index says the workers held.
async fn recovered_arbiter(host: DeviceId, index: &SqliteIndexStore) -> Result<Arbiter, String> {
    let mut arbiter = Arbiter::new(host);
    let mut recorded: BTreeMap<SessionId, Vec<String>> = BTreeMap::new();
    for (resource, session) in index.claims().await.map_err(|e| e.to_string())? {
        recorded.entry(session).or_default().push(resource);
    }
    for (session, resources) in recorded {
        arbiter.holding(session, resources);
    }
    // Already in the index.
    arbiter.take_changes();
    Ok(arbiter)
}

/// Opens the host's stores and configuration and reconciles the index.
///
/// # Errors
/// The configuration is invalid or a store cannot be opened.
#[expect(
    clippy::too_many_lines,
    reason = "one field for each piece of the daemon's state"
)]
pub async fn open<I>(
    ipc: I,
    settings: Settings,
    reports: mpsc::UnboundedSender<Report>,
) -> Result<Daemon<I>, String> {
    let root = StoreRoot::new(settings.root.clone());
    // Before any store is touched: a second daemon, or a reset under way,
    // must not share them.
    let held = RootLock::claim(&root.path().join("run")).map_err(|e| e.to_string())?;
    let config = Config::load(root.path()).map_err(|e| e.to_string())?;
    let host = settings.host;
    let index_fresh = !root.index_path().exists();
    let index = SqliteIndexStore::open(&root).map_err(|e| e.to_string())?;
    let index_fresh = index_fresh || index.was_recreated();
    store_sqlite::reconcile(&root, &index)
        .await
        .map_err(|e| e.to_string())?;
    let entries = index.sessions().await.map_err(|e| e.to_string())?;
    let rows = entries
        .iter()
        .map(|e| (e.id, clients::Row::from_entry(e)))
        .collect();
    let members: BTreeMap<SessionId, Member> = entries
        .into_iter()
        .map(|e| (e.id, Member::from(e)))
        .collect();
    let records = SqliteRecords::open(&root).map_err(|e| e.to_string())?;
    let runs = runs::recover(&root, &records, |s| members.contains_key(&s)).await?;
    let deleted = recovered_deletions(&root, &records).await?;
    let cleanups = recovered_cleanups(&records, |s| members.contains_key(&s)).await?;
    let arbiter = recovered_arbiter(host, &index).await?;
    let delivered = index
        .deliveries()
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(caller, target, turn)| ((caller, target), turn))
        .collect();
    // Every folder a session works in, its own and the others it was
    // given: a snapshot any is inside of is kept.
    let workspaces: Vec<(SessionId, PathBuf)> = members
        .iter()
        .flat_map(|(s, m)| {
            std::iter::once(&m.workspace.path)
                .chain(&m.workspace.dirs)
                .map(|dir| (*s, PathBuf::from(dir)))
        })
        .collect();
    // Done before any client is let in: an import admitted meanwhile could
    // start inside a snapshot about to go.
    let swept = root.clone();
    let failed = tokio::task::spawn_blocking(move || clean_snapshots_now(&swept, &workspaces))
        .await
        .map_err(|e| format!("sweeping snapshots no session has: {e}"))?;
    for why in failed {
        let _ = reports.send(Report::Warning(why));
    }
    let (msgs, inbox) = mpsc::unbounded_channel();
    Ok(Daemon {
        _held: held,
        ipc,
        host,
        label: None,
        peers: BTreeMap::new(),
        roster: BTreeMap::new(),
        paths: BTreeMap::new(),
        repos: BTreeMap::new(),
        hosts: BTreeMap::new(),
        calls: BTreeMap::new(),
        next_call: 0,
        queued: BTreeMap::new(),
        next_peer: Arc::new(AtomicU64::new(0)),
        net: None,
        approvals: approvals::Approvals::default(),
        workers_dir: root.path().join("run").join("workers"),
        root,
        config,
        index: Arc::new(index),
        index_fresh,
        arbiter,
        conns: BTreeMap::new(),
        generation: 0,
        unresponsive: BTreeMap::new(),
        dead: BTreeSet::new(),
        scanned: false,
        barrier: None,
        members,
        waits: BTreeMap::new(),
        forwards: BTreeMap::new(),
        deadlines: BTreeMap::new(),
        next_asked: 0,
        reprobes: BTreeMap::new(),
        delivered,
        prechecking: BTreeSet::new(),
        scan: Scan::Idle,
        spawning: BTreeMap::new(),
        attempts: 0,
        found_starting: BTreeSet::new(),
        setting_up: BTreeMap::new(),
        setups: 0,
        set_up: BTreeMap::new(),
        reconciling: BTreeMap::new(),
        runs,
        resolving: BTreeMap::new(),
        records: Arc::new(records),
        finder: Arc::new(host_files::Finder::new()),
        rows,
        sent: BTreeMap::new(),
        greeted: BTreeSet::new(),
        dirty: BTreeSet::new(),
        indexing: BTreeMap::new(),
        deleted,
        importing: BTreeSet::new(),
        imported: BTreeMap::new(),
        admitted: BTreeMap::new(),
        reserved: BTreeMap::new(),
        closing_dirs: Arc::default(),
        locals: locals::Locals::default(),
        companions: companions::Companions::recovered(cleanups),
        flushing: false,
        collecting: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        msgs,
        inbox,
        reports,
        settings,
        screen: None,
    })
}

/// Removes what a crash left of a log being made or removed (see
/// [`StoreRoot::leftovers`]) of sessions no process holds: `held` are
/// those found held at the first scan, and nothing else starts before.
fn remove_leftovers(root: &StoreRoot, held: &BTreeSet<SessionId>) {
    let left = match root.leftovers() {
        Ok(left) => left,
        Err(e) => return log(&format!("listing what crashes left: {e}")),
    };
    for (session, path) in left {
        if held.contains(&session) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => log(&format!("removed {}, left by a crash", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log(&format!("removing {}: {e}", path.display())),
        }
    }
}

/// Removes snapshot directories whose session no longer exists, unless a
/// folder of `workspaces` is inside one. Worktrees may hold the user's
/// work and are never removed. What could not be removed, said.
fn clean_snapshots_now(root: &StoreRoot, workspaces: &[(SessionId, PathBuf)]) -> Vec<String> {
    let mut failed = Vec::new();
    let dir = root.path().join("workspaces").join("snapshots");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return failed,
        Err(e) => {
            failed.push(format!(
                "snapshots in {} cannot be listed: {e}",
                dir.display()
            ));
            return failed;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let session = entry
            .file_name()
            .to_str()
            .and_then(unhex::<16>)
            .map(SessionId);
        if session.is_some_and(|s| root.session_path(s).exists()) {
            continue;
        }
        match collie_config::inside(&path, workspaces) {
            Ok(users) if users.is_empty() => {}
            Ok(users) => {
                log(&format!(
                    "keeping snapshot {}: {} sessions work inside it",
                    path.display(),
                    users.len()
                ));
                continue;
            }
            Err(why) => {
                log(&format!(
                    "keeping snapshot {}: who works inside it cannot be told ({why})",
                    path.display()
                ));
                continue;
            }
        }
        failed.extend(clients::remove_snapshot(&path));
    }
    failed
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    /// This host's ID.
    #[must_use]
    pub fn host(&self) -> DeviceId {
        self.host
    }

    /// The host's configuration.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The host's data directory.
    #[must_use]
    pub fn root(&self) -> &std::path::Path {
        self.root.path()
    }

    /// Makes companion shells through `shells`; without it, sessions get
    /// none and asking for one is refused.
    #[must_use]
    pub fn with_shells(mut self, shells: Arc<dyn crate::shells::Shells>) -> Self {
        self.companions.attach(shells);
        self
    }

    /// Serves clients the remote desktop through `screens`.
    #[must_use]
    pub fn with_screen(mut self, screens: crate::screen::Screens) -> Self {
        self.screen = Some(screens);
        self
    }

    /// Where peers' connections go.
    #[must_use]
    pub fn peers(&self) -> Handle {
        Handle {
            msgs: self.msgs.clone(),
            next_peer: self.next_peer.clone(),
            front: None,
        }
    }

    /// Runs until `reports` closes.
    pub async fn run(mut self) {
        self.resume_cleanups();
        let mut scans = tokio::time::interval(self.settings.scan_every);
        let mut launches = tokio::time::interval(LAUNCH_SCAN);
        let mut collections = tokio::time::interval(GC_EVERY);
        let mut reprobes = tokio::time::interval(REPROBE_TICK);
        let mut prunes = tokio::time::interval(PRUNE_EVERY);
        loop {
            let barrier = self.barrier.as_ref().map(|(_, deadline)| *deadline);
            tokio::select! {
                _ = scans.tick() => {
                    if self.reports.is_closed() {
                        return;
                    }
                    self.scan();
                }
                _ = launches.tick(), if !self.spawning.is_empty() => self.scan(),
                _ = collections.tick() => self.collect_garbage(),
                _ = reprobes.tick() => self.reprobe(),
                _ = prunes.tick() => self.prune_cleanups(UnixMillis(front::now_ms()), CLEANUP_KEPT).await,
                () = sleep_until(barrier), if barrier.is_some() => self.barrier_expired(),
                msg = self.inbox.recv() => {
                    let Some(msg) = msg else { return };
                    self.handle(msg).await;
                }
            }
            // Whatever made it so (the first scan, a barrier lifted or
            // run out, a message): a client that came first hears it too.
            self.tell_ready();
        }
    }

    /// Tells the daemon's owner, and the Inbox, what happened.
    fn report(&mut self, report: Report) {
        match &report {
            Report::Live(session) => {
                self.ask_status(*session);
                self.touch(*session);
            }
            Report::Dead(session) => self.stopped(*session),
            Report::Lost { session, .. } | Report::Unresponsive { session, .. } => {
                self.touch(*session);
            }
            Report::Warning(_)
            | Report::Online { .. }
            | Report::PortTaken(_)
            | Report::Offline(_) => {}
        }
        let _ = self.reports.send(report);
    }

    /// Deletes blobs no session references any more, unless a collection
    /// is running already.
    fn collect_garbage(&self) {
        if self.collecting.swap(true, Ordering::AcqRel) {
            return;
        }
        let (root, collecting) = (self.root.clone(), self.collecting.clone());
        tokio::spawn(async move {
            let blobs = store_sqlite::FileBlobStore::new(root.blobs_dir());
            match store_sqlite::collect_garbage(&root, &blobs, GC_GRACE).await {
                Ok(0) => {}
                Ok(n) => log(&format!("collected {n} unreferenced blobs")),
                Err(e) => log(&format!("collecting blobs: {e}")),
            }
            collecting.store(false, Ordering::Release);
        });
    }

    fn me(&self, session: SessionId) -> SessionRef {
        SessionRef {
            host: self.host,
            session,
        }
    }

    fn root_of(&self, session: SessionId) -> Option<SessionRef> {
        let member = self.members.get(&session)?;
        Some(member.budget.map_or(self.me(session), |b| b.root))
    }

    fn link(&self, session: SessionId) -> Option<&Link> {
        self.conns
            .get(&session)
            .filter(|c| c.heard)
            .and_then(|c| c.link.as_ref())
    }

    /// A worker is starting on `session`: launched by this host, or found
    /// holding it before it listens.
    fn starting(&self, session: SessionId) -> bool {
        self.spawning.contains_key(&session)
            || self.found_starting.contains(&session)
            || self.setting_up.contains_key(&session)
    }

    fn ready(&self) -> bool {
        self.scanned && self.barrier.is_none()
    }

    // ------------------------------------------------------------ presence

    /// Looks over the workers' presence files off the daemon's loop, one
    /// look at a time: asked for meanwhile, another follows it.
    fn scan(&mut self) {
        if self.scan != Scan::Idle {
            self.scan = Scan::Again;
            return;
        }
        self.scan = Scan::Running;
        let (dir, msgs) = (self.workers_dir.clone(), self.msgs.clone());
        tokio::task::spawn_blocking(move || {
            let found =
                presence::scan(&dir).map_err(|e| format!("scanning {}: {e}", dir.display()));
            let _ = msgs.send(Msg::Scanned(found));
        });
    }

    /// What a look over the presence files found.
    async fn scanned(&mut self, found: Result<Vec<Found>, String>) {
        let again = self.scan == Scan::Again;
        self.scan = Scan::Idle;
        if again {
            self.scan();
        }
        let found = match found {
            Ok(found) => found,
            Err(e) => return log(&e),
        };
        let now = Instant::now();
        let first = !self.scanned;
        let mut live = BTreeSet::new();
        for found in found {
            match found {
                Found::Live { session, record } => {
                    self.found_starting.remove(&session);
                    live.insert(session);
                    self.dead.remove(&session);
                    let waiting = self.unresponsive.get(&session).is_some_and(|r| r.at > now);
                    if !self.conns.contains_key(&session) && !waiting {
                        self.connect(session, WorkerEndpoint(record.endpoint));
                    }
                }
                Found::Dead { session } => {
                    self.found_starting.remove(&session);
                    if self.dead.insert(session) {
                        self.died(session).await;
                    }
                }
                // Its process holds the session: occupied, until it says
                // where it listens (live) or its process is gone (dead).
                Found::Starting { session } => {
                    self.dead.remove(&session);
                    self.found_starting.insert(session);
                    live.insert(session);
                }
            }
        }
        if first {
            self.scanned = true;
            remove_leftovers(&self.root, &live);
            // What the index says about sessions that are not alive is void.
            let holders: BTreeSet<SessionId> = self
                .index
                .claims()
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|(_, s)| s)
                .collect();
            for session in holders.difference(&live) {
                let answers = self.arbiter.gone(*session);
                self.settle(answers).await;
            }
            // One not yet listening is not waited for: it may be a one-shot
            // writer that never will.
            let unheard: BTreeSet<SessionId> = live
                .into_iter()
                .filter(|s| !self.found_starting.contains(s))
                .filter(|s| !self.conns.get(s).is_some_and(|c| c.heard))
                .collect();
            if !unheard.is_empty() {
                self.barrier = Some((unheard, now + BARRIER));
            }
        }
        let late: Vec<SessionId> = self
            .spawning
            .iter()
            .filter(|(s, p)| {
                p.deadline <= now
                    && p.attempt.abandoned.is_none()
                    && !self.conns.get(s).is_some_and(|c| c.heard)
            })
            .map(|(s, _)| *s)
            .collect();
        for session in late {
            self.abandon(
                session,
                format!(
                    "the worker did not come up within {} s; see logs/workers/{}.log",
                    self.settings.launch_timeout.as_secs_f32(),
                    hex(&session.0)
                ),
            );
        }
    }

    fn connect(&mut self, session: SessionId, endpoint: WorkerEndpoint) {
        self.generation += 1;
        let generation = self.generation;
        let (ipc, msgs, root) = (self.ipc.clone(), self.msgs.clone(), self.root.clone());
        let task = tokio::spawn(async move {
            if let Ok(store) = SqliteEventStore::open(&root, session, Access::Reader) {
                let origin = store.origin().clone();
                let _ = msgs.send(Msg::Origin {
                    session,
                    generation,
                    origin,
                });
            }
            let heard_msgs = msgs.clone();
            let why = match link::run(&ipc, session, &endpoint, move |heard| {
                let _ = heard_msgs.send(Msg::Heard {
                    session,
                    generation,
                    heard,
                });
            })
            .await
            {
                Ok(()) => "the worker closed the connection".to_owned(),
                Err(e) => e.to_string(),
            };
            let _ = msgs.send(Msg::Ended {
                session,
                generation,
                why,
            });
        });
        self.conns.insert(
            session,
            Conn {
                generation,
                task: task.abort_handle(),
                link: None,
                heard: false,
                statuses: (0, 0),
                reading: None,
            },
        );
    }

    /// The origin of a worker's session, read as it was connected to.
    fn origin_read(
        &mut self,
        session: SessionId,
        generation: u64,
        origin: &core_ports::SessionOrigin,
    ) {
        // Not from a worker since gone: its session may be too.
        if self.conns.get(&session).map(|c| c.generation) == Some(generation) {
            self.members.insert(session, Member::from_origin(origin));
            self.appeared(session, origin.created_at);
        }
    }

    fn barrier_expired(&mut self) {
        let Some((unheard, _)) = self.barrier.take() else {
            return;
        };
        for session in unheard {
            self.mark_unresponsive(session);
        }
    }

    /// Lets go of a worker that holds its lock but does not answer: what
    /// it holds stays frozen, and it is probed again later.
    fn mark_unresponsive(&mut self, session: SessionId) {
        if let Some(conn) = self.conns.remove(&session) {
            conn.task.abort();
        }
        self.retire_worker(session);
        let retry = if let Some(retry) = self.unresponsive.get(&session) {
            Retry {
                at: Instant::now() + retry.delay,
                delay: (retry.delay * 2).min(RETRY_MAX),
            }
        } else {
            let holding = self.arbiter.held_by(session);
            if holding.is_empty() && self.index_fresh {
                self.report(Report::Warning(format!(
                    "{} does not answer and index.db was recreated: \
                     what it holds is unknown and treated as nothing",
                    hex(&session.0)
                )));
            }
            self.report(Report::Unresponsive { session, holding });
            Retry {
                at: Instant::now() + RETRY_FIRST,
                delay: RETRY_FIRST * 2,
            }
        };
        self.unresponsive.insert(session, retry);
        if let Some((unheard, _)) = &mut self.barrier {
            unheard.remove(&session);
            if unheard.is_empty() {
                self.barrier = None;
            }
        }
    }

    /// The session's worker is dead: what it held is free, and whoever
    /// waited for it learns.
    async fn died(&mut self, session: SessionId) {
        if let Some(conn) = self.conns.remove(&session) {
            conn.task.abort();
        }
        self.unresponsive.remove(&session);
        if let Some((unheard, _)) = &mut self.barrier {
            unheard.remove(&session);
            if unheard.is_empty() {
                self.barrier = None;
            }
        }
        self.retire_worker(session);
        let answers = self.arbiter.gone(session);
        self.settle(answers).await;
        if let Err(e) = self.index.replace_claims(session, Vec::new()).await {
            log(&format!("forgetting what {} held: {e}", hex(&session.0)));
        }
        // A launch under way is not failed here: the hold found let go may
        // be another's (an import's), before its worker took it. The
        // launch learns of its own worker's exit.
        self.recheck(session);
        // What it wrote last, unless an event already had it indexed.
        if self.members.contains_key(&session) {
            self.index_session(session);
        }
        let told = self.approvals.gone(session);
        self.tell_approvals(told);
        self.report(Report::Dead(session));
    }

    /// Reads which approvals `session`'s log shows waiting. Started once
    /// its live events flow, so nothing decided from then on is missed.
    ///
    /// What it finds is for the worker connection it was read for: once
    /// that is gone, it is dropped. A read that fails is tried again.
    fn read_pending(&mut self, session: SessionId) {
        let Some(generation) = self.conns.get(&session).map(|c| c.generation) else {
            return;
        };
        self.approvals.reading(session);
        let (root, msgs, host) = (self.root.clone(), self.msgs.clone(), self.host);
        // Tried until read, for as long as this worker is connected: its
        // connection's end stops it.
        let read = tokio::spawn(async move {
            let mut pause = Duration::from_millis(100);
            let mut said = false;
            loop {
                // A page at a time, keeping only what approvals are made of.
                let read = async {
                    let store = SqliteEventStore::open(&root, session, Access::Reader).ok()?;
                    let mut kept = Vec::new();
                    let mut after = core_schema::ids::Seq(0);
                    loop {
                        let page = store.read_since(after, 1024, 4 << 20).await.ok()?;
                        let next = page.events.last().map(|p| p.updated_seq);
                        kept.extend(page.events.into_iter().map(|p| p.event).filter(|e| {
                            matches!(e, Event::ApprovalRequested(_) | Event::ApprovalResolved(_))
                        }));
                        match next {
                            Some(next) if page.more => after = next,
                            _ => return Some(kept),
                        }
                    }
                };
                if let Some(events) = read.await {
                    let approvals = front::pending_in(host, session, &events);
                    let _ = msgs.send(Msg::Pending {
                        session,
                        generation,
                        approvals,
                    });
                    return;
                }
                if pause == PENDING_PAUSE_MAX && !std::mem::replace(&mut said, true) {
                    log(&format!(
                        "what {} waits on cannot be read yet",
                        hex(&session.0)
                    ));
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(PENDING_PAUSE_MAX);
            }
        });
        if let Some(conn) = self.conns.get_mut(&session) {
            conn.reading = Some(read.abort_handle());
        }
    }

    /// What `session`'s log shows waiting, read for worker connection
    /// `generation`: dropped when that worker has died or been replaced.
    fn pending_read(
        &mut self,
        session: SessionId,
        generation: u64,
        approvals: Vec<PendingApproval>,
    ) {
        if self.conns.get(&session).map(|c| c.generation) == Some(generation) {
            let told = self.approvals.found(session, approvals);
            self.tell_approvals(told);
        }
    }

    // ------------------------------------------------------------ messages

    async fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Heard {
                session,
                generation,
                heard,
            } => {
                if self.conns.get(&session).map(|c| c.generation) == Some(generation) {
                    self.heard(session, heard).await;
                }
            }
            Msg::Ended {
                session,
                generation,
                why,
            } => {
                if self.conns.get(&session).map(|c| c.generation) == Some(generation) {
                    self.ended(session, why);
                }
            }
            Msg::ImportFound(found) => self.import_found(*found),
            Msg::Imported(ended) => self.imported(*ended),
            Msg::Run(run, event) => self.run_event(run, *event),
            Msg::Origin {
                session,
                generation,
                origin,
            } => self.origin_read(session, generation, &origin),
            Msg::Launched {
                session,
                attempt,
                result,
            } => {
                if let Err(why) = result {
                    self.attempt_ended(session, attempt, &why);
                }
            }
            Msg::Exited {
                session,
                attempt,
                status,
            } => self.attempt_exited(session, attempt, &status),
            Msg::Answer {
                to,
                caller,
                outcome,
                delivered,
            } => {
                if let Some((target, reached)) = delivered {
                    self.delivered_to(caller, target, reached);
                }
                self.answer(to, outcome);
            }
            Msg::Chased { then, cycle } => self.chased(then, cycle).await,
            Msg::Expired { to } => self.expired(to),
            Msg::Scanned(found) => self.scanned(found).await,
            Msg::Reprobed {
                ticket,
                known,
                cycle,
            } => self.reprobed(ticket, &known, cycle),
            Msg::Forwarded { to, wait, reply } => self.forwarded(to, wait, reply),
            Msg::DialFailed { host, why } => self.dial_failed(host, &why),
            Msg::Roster { peers, paths } => self.roster_changed(peers, paths),
            Msg::Peer { id, event } => self.peer_event(id, event).await,
            Msg::Joined { label, net } => self.joined(label, net),
            Msg::Replied { peer, id, reply } => self.replied(peer, id, reply),
            Msg::Indexed(session) => self.indexed(session),
            Msg::Cleanup(msg) => self.cleanup_msg(msg).await,
            Msg::SetUp(ended) => self.set_up_ended(ended),
            Msg::Reconciled(done) => self.reconciled(*done),
            Msg::Closing { session, wrote } => self.closing_ended(session, &wrote),
            Msg::Pending {
                session,
                generation,
                approvals,
            } => self.pending_read(session, generation, approvals),
            Msg::WaitChecked { to, checked } => self.wait_checked(to, checked),
            Msg::Prechecked {
                ticket,
                request,
                checked,
            } => self.prechecked(ticket, *request, checked),
            Msg::Recheck(to) => self.check(to),
            Msg::FlushInbox => self.flush_inbox(),
            Msg::Status {
                session,
                generation,
                asked,
                status,
            } => self.status_heard((session, generation, asked), &status),
            Msg::Local { id, event } => self.local_event(id, event).await,
            Msg::Renamed { session, wrote } => self.renamed(session, &wrote),
            Msg::Shell {
                session,
                generation,
                outcome,
            } => self.shell_settled(session, generation, outcome).await,
        }
    }

    /// `caller`'s prompt reached `target` so: what a wait with no turn
    /// named waits for, kept for after a restart too (one not kept is
    /// named by its turn then).
    fn delivered_to(
        &mut self,
        caller: SessionRef,
        target: SessionId,
        reached: core_ports::Reached,
    ) {
        self.delivered.insert((caller, target), reached);
        let index = self.index.clone();
        tokio::spawn(async move {
            if let Err(e) = index.record_delivery(caller, target, reached).await {
                log(&format!("recording a delivery: {e}"));
            }
        });
    }

    /// A request's probes came back, finding `cycle` if it is in one.
    async fn chased(&mut self, then: Then, cycle: Option<Vec<SessionRef>>) {
        // The worker that asked is gone, or was replaced, while the probes
        // ran: nothing is granted to, or waited for, a request no one makes
        // any more.
        if !self.asks(then.ticket()) {
            self.arbiter.settled(then.ticket());
            return;
        }
        // Withdrawn while its probes were out: answered already.
        if !self.arbiter.settled(then.ticket()) {
            return;
        }
        match (cycle, then) {
            (Some(cycle), then) => {
                self.answer(To::Worker(then.ticket()), CoordOutcome::Deadlock { cycle });
            }
            (None, Then::Resource(ticket, request)) => {
                self.resource(ticket, request, true).await;
            }
            (None, Then::Session(ticket, request)) => {
                self.session(ticket, request, sessions::Passed::Chased);
            }
        }
    }

    async fn heard(&mut self, session: SessionId, heard: Heard) {
        match heard {
            Heard::Connected(link) => {
                if let Some(conn) = self.conns.get_mut(&session) {
                    conn.link = Some(link);
                }
            }
            Heard::Holding(resources) => {
                let answers = self.arbiter.holding(session, resources);
                self.settle(answers).await;
                let first = self
                    .conns
                    .get_mut(&session)
                    .is_some_and(|c| !std::mem::replace(&mut c.heard, true));
                if !first {
                    return;
                }
                self.unresponsive.remove(&session);
                if let Some((unheard, _)) = &mut self.barrier {
                    unheard.remove(&session);
                    if unheard.is_empty() {
                        self.barrier = None;
                    }
                }
                self.report(Report::Live(session));
                // What it wrote while no host listened (it is followed from
                // its log's end) reaches the index now, not with its next
                // event.
                self.index_session(session);
                self.started(session);
                self.recheck(session);
                self.read_pending(session);
            }
            Heard::Withdraw(id) => {
                if let Some(worker) = self.conns.get(&session).map(|c| c.generation) {
                    self.withdraw(Ticket {
                        session,
                        worker,
                        id,
                    });
                }
            }
            Heard::Coordinate { id, request } => {
                let Some(worker) = self.conns.get(&session).map(|c| c.generation) else {
                    return;
                };
                let ticket = Ticket {
                    session,
                    worker,
                    id,
                };
                if let Some(limit) = limit_of(&request) {
                    self.arm(To::Worker(ticket), limit.duration());
                }
                if !self.ready() {
                    self.deliver(vec![Answer {
                        to: ticket,
                        outcome: CoordOutcome::Unavailable,
                    }]);
                    return;
                }
                match request {
                    CoordRequest::Resource(request) => self.resource(ticket, request, false).await,
                    CoordRequest::Session(request) => {
                        self.session(ticket, request, sessions::Passed::Nothing);
                    }
                }
            }
            Heard::Event(persisted) => {
                self.approval_event(session, &persisted.event);
                self.inbox_event(session, &persisted);
                // A prompt dropped ends a wait for it, and may leave the
                // session idle.
                if matches!(
                    persisted.event,
                    Event::TurnEnded { .. } | Event::ApprovalRequested(_) | Event::PromptDropped(_)
                ) {
                    self.recheck(session);
                }
            }
        }
    }

    /// A resource request. `chased`: the probes it needed came back
    /// clear; the arbiter's own check is the last word.
    async fn resource(&mut self, ticket: Ticket, request: ResourceRequest, chased: bool) {
        if !chased
            && let ResourceRequest::Claim { resource } | ResourceRequest::Wait { resource, .. } =
                &request
            && let Some(holder) = self.arbiter.holder(resource)
            && holder != ticket.session
            && self.chased_first(
                self.me(ticket.session),
                self.me(holder),
                Then::Resource(ticket, request.clone()),
            )
        {
            return;
        }
        // On a copy of the state, so to speak: put back if what changed
        // cannot be recorded, and only the requester learns of it.
        let before = self.arbiter.clone();
        let answers = self.arbiter.request(ticket, request);
        if let Err(e) = self.record_claims().await {
            self.arbiter = before;
            return self.deliver(vec![Answer {
                to: ticket,
                outcome: CoordOutcome::Refused(format!("the host could not record it: {e}")),
            }]);
        }
        self.deliver(answers);
    }

    /// Arms the deadline of the wait `to`, `after` from now: as it is
    /// received, so time spent admitting it is part of its limit.
    fn arm(&mut self, to: To, after: Duration) {
        let msgs = self.msgs.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = msgs.send(Msg::Expired { to });
        })
        .abort_handle();
        let at = Instant::now() + after;
        if let Some(old) = self.deadlines.insert(to, Deadline { at, timer }) {
            old.timer.abort();
        }
    }

    /// What is left of the limit of `to`'s wait, if it has one.
    fn left(&self, to: To) -> Option<Duration> {
        self.deadlines
            .get(&to)
            .map(|d| d.at.saturating_duration_since(Instant::now()))
    }

    /// The one ending of what `to` asked, however it ends (answered,
    /// withdrawn, out of time, its asker gone): everything it owns goes,
    /// wherever it stands (a resource's queue, its deadlock check, its
    /// probes, its wait here, its wait handed to another host, its timer).
    /// True if it was still open, and the caller answers it.
    fn finish(&mut self, to: To) -> bool {
        if let Some(deadline) = self.deadlines.remove(&to) {
            deadline.timer.abort();
        }
        let mut open = self.waits.remove(&to).is_some();
        let To::Worker(ticket) = to else {
            return open;
        };
        self.reprobes.remove(&ticket);
        open |= self.arbiter.withdraw(ticket);
        open |= self.prechecking.remove(&ticket);
        // Its probes find it gone when they come back.
        open |= self.arbiter.settled(ticket);
        self.arbiter.session_waited(ticket);
        if let Some(forward) = self.forwards.remove(&ticket) {
            self.unforward(ticket, &forward);
            open = true;
        }
        open
    }

    /// Takes back a wait handed to another host: out of the queue for its
    /// link if not sent yet, else cancelled there. One sent on a link
    /// since lost ended there with the link.
    fn unforward(&mut self, ticket: Ticket, forward: &Forward) {
        if let Some(queue) = self.queued.get_mut(&forward.host) {
            let before = queue.len();
            queue.retain(|(body, _)| {
                !matches!(body, Request::Session { asked, .. } if *asked == forward.asked)
            });
            if queue.len() != before {
                return;
            }
        }
        if let Some(conn) = self
            .hosts
            .get(&forward.host)
            .and_then(|p| self.peers.get(p))
        {
            conn.send(core_schema::control::Control::Notice(
                core_schema::control::Notice::CancelWait {
                    caller: self.me(ticket.session),
                    asked: forward.asked,
                },
            ));
        }
    }

    /// Ends every request of `session`'s worker, gone: none is answered.
    fn retire_worker(&mut self, session: SessionId) {
        let mut open: BTreeSet<To> = self
            .deadlines
            .keys()
            .chain(self.waits.keys())
            .filter(|to| to.is_from(session))
            .copied()
            .collect();
        open.extend(
            self.forwards
                .keys()
                .chain(&self.prechecking)
                .chain(self.reprobes.keys())
                .filter(|t| t.session == session)
                .map(|t| To::Worker(*t)),
        );
        for to in open {
            self.finish(to);
        }
        self.arbiter.frozen(session);
    }

    /// The agent no longer waits for `ticket`: it ends wherever it waits,
    /// answered as cancelled. Nothing the session holds is released.
    fn withdraw(&mut self, ticket: Ticket) {
        let to = To::Worker(ticket);
        if self.finish(to) {
            self.answer(to, CoordOutcome::Cancelled);
        }
    }

    /// Host `peer`'s agent no longer waits for what it asked as `asked`.
    pub(super) fn cancelled(&mut self, peer: u64, asked: u64) {
        let ended: Vec<To> = self
            .waits
            .keys()
            .chain(self.deadlines.keys())
            .filter(
                |to| matches!(to, To::Peer { peer: p, asked: a, .. } if *p == peer && *a == asked),
            )
            .copied()
            .collect();
        for to in ended {
            if self.finish(to) {
                self.answer(to, CoordOutcome::Cancelled);
            }
        }
    }

    /// Whether the worker that asked `ticket` is still the session's.
    fn asks(&self, ticket: Ticket) -> bool {
        self.conns
            .get(&ticket.session)
            .is_some_and(|c| c.generation == ticket.worker)
    }

    /// A wait's limit ran out: it ends as `TimedOut` wherever it stands
    /// (see [`Self::finish`]), unless it ended first. Nothing the session
    /// holds is released.
    fn expired(&mut self, to: To) {
        if self.deadlines.contains_key(&to) && self.finish(to) {
            self.answer(to, CoordOutcome::TimedOut);
        }
    }

    fn ended(&mut self, session: SessionId, why: String) {
        let was_heard = self.conns.get(&session).is_some_and(|c| c.heard);
        if was_heard {
            // Probably exiting: the next scan tells. Meanwhile what it holds
            // stays held, and it is reconnected at once if it lives.
            self.conns.remove(&session);
            self.retire_worker(session);
            self.unresponsive.insert(
                session,
                Retry {
                    at: Instant::now(),
                    delay: RETRY_FIRST,
                },
            );
            self.report(Report::Lost { session, why });
        } else {
            // It holds its lock and did not answer in time.
            self.mark_unresponsive(session);
        }
    }

    /// Persists the lock table's changes, then delivers the answers. For
    /// what already happened (a session gone, holding, frozen): a failed
    /// write is said, and put right at the next start, which voids the
    /// claims of sessions not alive and asks those alive what they hold.
    async fn settle(&mut self, answers: Vec<Answer>) {
        if let Err(e) = self.record_claims().await {
            log(&format!("recording claims: {e}"));
        }
        self.deliver(answers);
    }

    /// Writes the lock table's changes since the last write, in one
    /// transaction.
    async fn record_claims(&mut self) -> Result<(), PortError> {
        let changes: Vec<(String, Option<SessionId>)> = self
            .arbiter
            .take_changes()
            .into_iter()
            .map(|change| match change {
                Change::Granted { resource, to } => (resource, Some(to)),
                Change::Freed { resource } => (resource, None),
            })
            .collect();
        if changes.is_empty() {
            return Ok(());
        }
        self.index.apply_claims(changes).await
    }

    /// Answers workers' requests, each its last word: what it still owned
    /// goes (see [`Self::finish`]).
    fn deliver(&mut self, answers: Vec<Answer>) {
        for Answer { to, outcome } in answers {
            self.finish(To::Worker(to));
            // Meant for a worker since replaced: its successor reuses IDs.
            if !self.asks(to) {
                continue;
            }
            if let Some(link) = self.conns.get(&to.session).and_then(|c| c.link.as_ref()) {
                link.tell(WorkerRequest::Coordinated { id: to.id, outcome });
            }
        }
    }

    /// Makes the workspace and starts the worker, off the daemon's loop,
    /// as a new attempt of the session's launch reserved in `spawning`.
    /// Where every session but `session` works or is about to: members'
    /// folders, launches' and admitted imports'.
    fn workers_besides(&self, session: SessionId) -> Vec<(SessionId, PathBuf)> {
        let members = self.members.iter().flat_map(|(other, m)| {
            std::iter::once(&m.workspace.path)
                .chain(&m.workspace.dirs)
                .map(|p| (*other, PathBuf::from(p)))
        });
        let launches = self
            .spawning
            .iter()
            .flat_map(|(other, s)| s.attempt.uses.iter().map(|p| (*other, p.clone())));
        let imports = self
            .admitted
            .iter()
            .flat_map(|(other, uses)| uses.iter().map(|p| (*other, p.clone())));
        members
            .chain(launches)
            .chain(imports)
            .filter(|(other, _)| *other != session)
            .collect()
    }

    fn launch(&mut self, launch: Launch, place: Where) {
        let session = launch.session;
        self.attempts += 1;
        let attempt = self.attempts;
        let (stop, stopped) = oneshot::channel::<()>();
        // Where it works, its other folders too.
        let uses: Vec<PathBuf> = match &place {
            Where::Plan(plan) => vec![plan.source.clone()],
            Where::Ready(workspace) => std::iter::once(&workspace.path)
                .chain(&workspace.dirs)
                .map(PathBuf::from)
                .collect(),
        };
        if let Some(spawning) = self.spawning.get_mut(&session) {
            spawning.attempt = Attempt {
                number: attempt,
                uses: uses.clone(),
                stop: Some(stop),
                abandoned: None,
            };
        }
        let msgs = self.msgs.clone();
        let closing = self.closing_dirs.clone();
        tokio::spawn(async move {
            let started = tokio::task::spawn_blocking(move || {
                admit(&closing, &uses)?;
                let workspace = match place {
                    Where::Plan(plan) => launch::prepare(&launch.root, &plan)?,
                    Where::Ready(workspace) => workspace,
                };
                launch::start(&launch, &workspace)
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            match started {
                Ok(mut child) => {
                    let _ = msgs.send(Msg::Launched {
                        session,
                        attempt,
                        result: Ok(()),
                    });
                    // Reaped here; the worker itself lives on if the host
                    // goes, but not if its attempt is given up on.
                    let waited = tokio::select! {
                        waited = child.wait() => waited,
                        Ok(()) = stopped => {
                            let _ = child.start_kill();
                            child.wait().await
                        }
                    };
                    let status = waited.map_or_else(|e| e.to_string(), |s| s.to_string());
                    let _ = msgs.send(Msg::Exited {
                        session,
                        attempt,
                        status,
                    });
                }
                Err(why) => {
                    let _ = msgs.send(Msg::Launched {
                        session,
                        attempt,
                        result: Err(why),
                    });
                }
            }
        });
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}
