//! The daemon's core (design §6–7): it finds the host's workers and stays
//! connected to them, arbitrates their coordination, and carries out the
//! session primitives their agents call.
//!
//! - A scan of the presence locks tells the living from the dead. Every
//!   live worker is subscribed to as its arbiter; nothing here owns a
//!   worker's lifetime, and cockpitd can die and come back at any time.
//! - What workers hold is persisted in `index.db` before `Held` goes out.
//!   After a start, nothing is granted until every worker alive at the
//!   first scan has reported what it holds, or 5 s have passed: a worker
//!   that has not answered by then is Unresponsive, its holdings stay
//!   frozen, and it is probed with a growing delay until it answers again
//!   or dies. cockpitd never ends a worker.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

mod front;
mod ring;

pub use ring::Gate;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use core_ports::{
    EventStore as _, IndexStore as _, PortResult, PushOutcome, PushSink, Transport, WorkerEndpoint,
    WorkerIpc,
};
use core_schema::collab::{
    Liveness, SessionRef, SessionRequest, SessionSummary, Spawn, SpawnBudget, WaitUntil, Workspace,
    WorkspaceMode,
};
use core_schema::control::{PendingApproval, Reply};
use core_schema::event::Event;
use core_schema::hex::{hex, unhex};
use core_schema::ids::{DeviceId, PromptId, RequestId, SessionId, TurnId};
use core_schema::worker::{CoordOutcome, CoordRequest, WorkerRequest};
use ipc_local::presence::{self, Found};
use store_sqlite::{Access, HostTrust, SqliteEventStore, SqliteIndexStore, StoreRoot};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::arbiter::{Answer, Arbiter, Change, Ticket};
use crate::collab::{self, Until};
use crate::config::Config;
use crate::launch::{self, Launch, Plan};
use crate::link::{self, Heard, Link};

/// How long the first scan's workers have to report what they hold.
pub const BARRIER: Duration = Duration::from_secs(5);
/// The first and the longest delay between probes of an unresponsive
/// worker.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// Sessions of one collaboration tree alive on a host at once.
pub const TREE_QUOTA: usize = 8;
/// How long a spawned worker has to come up.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);
/// How often to look for a spawned worker while one is coming up.
const LAUNCH_SCAN: Duration = Duration::from_millis(100);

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
    /// The host is not enrolled: this ticket, shown to an Admin, enrolls
    /// it.
    Enroll(String),
    /// The host's node is up, reachable here.
    Online {
        relays: Vec<String>,
        direct: Vec<std::net::SocketAddr>,
    },
}

/// Where the daemon keeps its state and how often it looks.
#[derive(Clone, Debug)]
pub struct Settings {
    pub root: PathBuf,
    pub scan_every: Duration,
}

/// A session as cockpitd knows it: what its log says it was started as.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Member {
    agent: String,
    workspace: Workspace,
    parent: Option<SessionRef>,
    budget: Option<SpawnBudget>,
}

impl Member {
    fn from_origin(origin: &core_ports::SessionOrigin) -> Self {
        Self {
            agent: origin.agent.clone(),
            workspace: origin.workspace.clone(),
            parent: origin.parent,
            budget: origin.budget,
        }
    }
}

struct Conn {
    generation: u64,
    task: AbortHandle,
    link: Option<Link>,
    /// It has reported what it holds.
    heard: bool,
}

struct Retry {
    at: Instant,
    delay: Duration,
}

struct Wait {
    target: SessionId,
    until: Until,
    wake_on_blocked: bool,
}

struct Spawning {
    ticket: Ticket,
    prompt: String,
    mode: Option<collab::Mode>,
    prompt_id: PromptId,
    root: SessionRef,
    deadline: Instant,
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
        origin: core_ports::SessionOrigin,
    },
    Launched {
        session: SessionId,
        result: Result<(), String>,
    },
    Exited {
        session: SessionId,
        status: String,
    },
    Answer {
        to: Ticket,
        outcome: CoordOutcome,
        /// A prompt reached `target` for this turn.
        delivered: Option<(SessionId, TurnId)>,
    },
    WaitChecked {
        ticket: Ticket,
        result: Option<core_schema::collab::Waited>,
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
    Pushed {
        device: DeviceId,
        token: String,
        outcome: PortResult<PushOutcome>,
    },
    /// The approvals a session's log shows waiting.
    Pending {
        session: SessionId,
        approvals: Vec<PendingApproval>,
    },
    /// The host is on the network: trust now lives here.
    Joined(Arc<dyn Gate>),
}

/// Hands the daemon its peers' connections; made by [`Daemon::peers`].
#[derive(Clone, Debug)]
pub struct Handle {
    msgs: mpsc::UnboundedSender<Msg>,
    next_peer: Arc<AtomicU64>,
}

impl Handle {
    /// The host joined its Trust Ring; `gate` decides trust from now on.
    pub fn joined(&self, gate: Arc<dyn Gate>) {
        let _ = self.msgs.send(Msg::Joined(gate));
    }

    /// Serves a verified peer's connection until it ends. `dialed`: this
    /// host opened it, so it opens Ch0 too.
    pub fn serve<T: Transport + 'static>(&self, transport: T, peer: net_iroh::Peer, dialed: bool) {
        let id = self.next_peer.fetch_add(1, Ordering::Relaxed);
        let (tx, outbox) = mpsc::unbounded_channel();
        let msgs = self.msgs.clone();
        let _ = msgs.send(Msg::Peer {
            id,
            event: front::PeerEvent::Connected { peer, tx },
        });
        tokio::spawn(async move {
            let frames = msgs.clone();
            let ended = front::pump(transport, dialed, outbox, move |frame| {
                let _ = frames.send(Msg::Peer {
                    id,
                    event: front::PeerEvent::Frame(frame),
                });
            })
            .await;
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

/// The pieces the daemon runs on, made by [`open`].
#[expect(
    missing_debug_implementations,
    reason = "holds channels and tasks; nothing to show"
)]
pub struct Daemon<I, P> {
    ipc: I,
    push_sink: P,
    host: DeviceId,
    trust: HostTrust,
    peers: BTreeMap<u64, front::PeerConn>,
    next_peer: Arc<AtomicU64>,
    /// Set once the host is on the network.
    gate: Option<Arc<dyn Gate>>,
    /// Approvals waiting for a decision, by session and request.
    pending: BTreeMap<(SessionId, RequestId), PendingApproval>,
    /// Decided while a log read for pending approvals ran: the read must
    /// not bring them back.
    settled: BTreeSet<(SessionId, RequestId)>,
    root: StoreRoot,
    workers_dir: PathBuf,
    config: Config,
    index: SqliteIndexStore,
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
    waits: BTreeMap<Ticket, Wait>,
    /// The last turn each caller's prompt reached each target in.
    delivered: BTreeMap<(SessionId, SessionId), TurnId>,
    spawning: BTreeMap<SessionId, Spawning>,
    msgs: mpsc::UnboundedSender<Msg>,
    inbox: mpsc::UnboundedReceiver<Msg>,
    reports: mpsc::UnboundedSender<Report>,
    settings: Settings,
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the OS provides randomness");
    bytes
}

#[expect(clippy::print_stderr, reason = "the daemon's log is its stderr")]
fn log(message: &str) {
    eprintln!("cockpitd: {message}");
}

/// Opens the host's stores and configuration and reconciles the index.
///
/// # Errors
/// The configuration is invalid or a store cannot be opened.
pub async fn open<I, P>(
    ipc: I,
    push_sink: P,
    settings: Settings,
    reports: mpsc::UnboundedSender<Report>,
) -> Result<Daemon<I, P>, String> {
    let root = StoreRoot::new(settings.root.clone());
    let config = Config::load(root.path()).map_err(|e| e.to_string())?;
    let trust = HostTrust::open(&root, random).map_err(|e| e.to_string())?;
    let secret = trust.secret_key().map_err(|e| e.to_string())?;
    let host = DeviceId(
        ed25519_dalek::SigningKey::from_bytes(&secret)
            .verifying_key()
            .to_bytes(),
    );
    let index_fresh = !root.index_path().exists();
    let index = SqliteIndexStore::open(&root).map_err(|e| e.to_string())?;
    let index_fresh = index_fresh || index.was_recreated();
    store_sqlite::reconcile(&root, &index)
        .await
        .map_err(|e| e.to_string())?;
    let members = index
        .sessions()
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|e| {
            (
                e.id,
                Member {
                    agent: e.agent,
                    workspace: e.workspace,
                    parent: e.parent,
                    budget: e.budget,
                },
            )
        })
        .collect();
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
    clean_snapshots(&root);
    let (msgs, inbox) = mpsc::unbounded_channel();
    Ok(Daemon {
        ipc,
        push_sink,
        host,
        trust,
        peers: BTreeMap::new(),
        next_peer: Arc::new(AtomicU64::new(0)),
        gate: None,
        pending: BTreeMap::new(),
        settled: BTreeSet::new(),
        workers_dir: root.path().join("run").join("workers"),
        root,
        config,
        index,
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
        delivered: BTreeMap::new(),
        spawning: BTreeMap::new(),
        msgs,
        inbox,
        reports,
        settings,
    })
}

/// Removes snapshot directories whose session no longer exists. Worktrees
/// may hold the user's work and are never removed.
fn clean_snapshots(root: &StoreRoot) {
    let dir = root.path().join("workspaces").join("snapshots");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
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
        if let Err(e) = vcs::remove(&path) {
            log(&format!("removing snapshot {}: {e}", path.display()));
            if let Err(e) = std::fs::remove_dir_all(&path) {
                log(&format!("removing {}: {e}", path.display()));
            }
        }
    }
}

impl<I, P> Daemon<I, P>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
    P: PushSink + Clone + 'static,
{
    /// This host's ID.
    #[must_use]
    pub fn host(&self) -> DeviceId {
        self.host
    }

    /// The host's network settings, from its configuration.
    #[must_use]
    pub fn network(&self) -> &crate::config::Network {
        &self.config.network
    }

    /// The host's data directory.
    #[must_use]
    pub fn root(&self) -> &std::path::Path {
        self.root.path()
    }

    /// Where peers' connections go.
    #[must_use]
    pub fn peers(&self) -> Handle {
        Handle {
            msgs: self.msgs.clone(),
            next_peer: self.next_peer.clone(),
        }
    }

    /// Runs until `reports` closes.
    pub async fn run(mut self) {
        let mut scans = tokio::time::interval(self.settings.scan_every);
        let mut launches = tokio::time::interval(LAUNCH_SCAN);
        loop {
            let barrier = self.barrier.as_ref().map(|(_, deadline)| *deadline);
            tokio::select! {
                _ = scans.tick() => {
                    if self.reports.is_closed() {
                        return;
                    }
                    self.scan().await;
                }
                _ = launches.tick(), if !self.spawning.is_empty() => self.scan().await,
                () = sleep_until(barrier), if barrier.is_some() => self.barrier_expired(),
                msg = self.inbox.recv() => {
                    let Some(msg) = msg else { return };
                    self.handle(msg).await;
                }
            }
        }
    }

    fn report(&self, report: Report) {
        let _ = self.reports.send(report);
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

    fn ready(&self) -> bool {
        self.scanned && self.barrier.is_none()
    }

    // ------------------------------------------------------------ presence

    async fn scan(&mut self) {
        let found = match presence::scan(&self.workers_dir) {
            Ok(found) => found,
            Err(e) => {
                log(&format!("scanning {}: {e}", self.workers_dir.display()));
                return;
            }
        };
        let now = Instant::now();
        let first = !self.scanned;
        let mut live = BTreeSet::new();
        for found in found {
            match found {
                Found::Live { session, record } => {
                    live.insert(session);
                    self.dead.remove(&session);
                    let waiting = self.unresponsive.get(&session).is_some_and(|r| r.at > now);
                    if !self.conns.contains_key(&session) && !waiting {
                        self.connect(session, WorkerEndpoint(record.endpoint));
                    }
                }
                Found::Dead { session } => {
                    if self.dead.insert(session) {
                        self.died(session).await;
                    }
                }
                Found::Starting { .. } => {}
            }
        }
        if first {
            self.scanned = true;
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
            let unheard: BTreeSet<SessionId> = live
                .into_iter()
                .filter(|s| !self.conns.get(s).is_some_and(|c| c.heard))
                .collect();
            if !unheard.is_empty() {
                self.barrier = Some((unheard, now + BARRIER));
            }
        }
        let late: Vec<SessionId> = self
            .spawning
            .iter()
            .filter(|(s, p)| p.deadline <= now && !self.conns.get(s).is_some_and(|c| c.heard))
            .map(|(s, _)| *s)
            .collect();
        for session in late {
            self.spawn_failed(
                session,
                &format!(
                    "the worker did not come up within {} s; see logs/workers/{}.log",
                    LAUNCH_TIMEOUT.as_secs(),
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
                let _ = msgs.send(Msg::Origin { session, origin });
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
            },
        );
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
        self.arbiter.frozen(session);
        self.waits.retain(|t, _| t.session != session);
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
        self.waits.retain(|t, _| t.session != session);
        let answers = self.arbiter.gone(session);
        self.settle(answers).await;
        if let Err(e) = self.index.replace_claims(session, Vec::new()).await {
            log(&format!("forgetting what {} held: {e}", hex(&session.0)));
        }
        self.spawn_failed(session, "the worker exited before it was ready");
        self.recheck(session);
        self.approvals_gone(session);
        self.settled.retain(|(s, _)| *s != session);
        self.report(Report::Dead(session));
    }

    /// Reads which approvals `session`'s log shows waiting. Started once
    /// its live events flow, so nothing decided from then on is missed.
    fn read_pending(&mut self, session: SessionId) {
        self.settled.retain(|(s, _)| *s != session);
        let (root, msgs, host) = (self.root.clone(), self.msgs.clone(), self.host);
        tokio::spawn(async move {
            let Ok(store) = SqliteEventStore::open(&root, session, Access::Reader) else {
                return;
            };
            let Ok(log) = store_sqlite::read_all(&store).await else {
                return;
            };
            let events: Vec<Event> = log.into_iter().map(|p| p.event).collect();
            let approvals = front::pending_in(host, session, &events);
            let _ = msgs.send(Msg::Pending { session, approvals });
        });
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
            Msg::Origin { session, origin } => {
                self.members.insert(session, Member::from_origin(&origin));
            }
            Msg::Launched { session, result } => {
                if let Err(why) = result {
                    self.spawn_failed(session, &why);
                }
            }
            Msg::Exited { session, status } => {
                if !self.conns.get(&session).is_some_and(|c| c.heard) {
                    self.spawn_failed(
                        session,
                        &format!(
                            "the worker exited ({status}); see logs/workers/{}.log",
                            hex(&session.0)
                        ),
                    );
                }
            }
            Msg::Answer {
                to,
                outcome,
                delivered,
            } => {
                if let Some((target, turn)) = delivered {
                    self.delivered.insert((to.session, target), turn);
                }
                self.deliver(vec![Answer { to, outcome }]);
            }
            Msg::Peer { id, event } => self.peer_event(id, event),
            Msg::Joined(gate) => self.gate = Some(gate),
            Msg::Replied { peer, id, reply } => self.replied(peer, id, reply),
            Msg::Pushed {
                device,
                token,
                outcome,
            } => self.pushed(device, &token, outcome),
            Msg::Pending { session, approvals } => {
                let settled = &self.settled;
                let approvals = approvals
                    .into_iter()
                    .filter(|a| !settled.contains(&(session, a.request_id)))
                    .collect();
                self.pending_found(session, approvals);
            }
            Msg::WaitChecked { ticket, result } => {
                let Some(waited) = result else { return };
                if self.waits.remove(&ticket).is_some() {
                    self.arbiter.session_waited(ticket);
                    self.deliver(vec![Answer {
                        to: ticket,
                        outcome: CoordOutcome::Waited(waited),
                    }]);
                }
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
                self.started(session);
                self.recheck(session);
                self.read_pending(session);
            }
            Heard::Coordinate { id, request } => {
                let ticket = Ticket { session, id };
                if !self.ready() {
                    self.deliver(vec![Answer {
                        to: ticket,
                        outcome: CoordOutcome::Unavailable,
                    }]);
                    return;
                }
                match request {
                    CoordRequest::Resource(request) => {
                        let answers = self.arbiter.request(ticket, request);
                        self.settle(answers).await;
                    }
                    CoordRequest::Session(request) => self.session(ticket, request),
                }
            }
            Heard::Event(persisted) => {
                self.approval_event(session, &persisted.event);
                if matches!(
                    persisted.event,
                    Event::TurnEnded { .. } | Event::ApprovalRequested(_)
                ) {
                    self.recheck(session);
                }
            }
        }
    }

    fn ended(&mut self, session: SessionId, why: String) {
        let was_heard = self.conns.get(&session).is_some_and(|c| c.heard);
        if was_heard {
            // Probably exiting: the next scan tells. Meanwhile what it holds
            // stays held, and it is reconnected at once if it lives.
            self.conns.remove(&session);
            self.arbiter.frozen(session);
            self.waits.retain(|t, _| t.session != session);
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

    /// Persists the lock table's changes, then delivers the answers.
    async fn settle(&mut self, answers: Vec<Answer>) {
        for change in self.arbiter.take_changes() {
            let written = match change {
                Change::Granted { resource, to } => self.index.grant_claim(resource, to).await,
                Change::Freed { resource } => self.index.release_claim(resource).await,
            };
            if let Err(e) = written {
                log(&format!("recording a claim: {e}"));
            }
        }
        self.deliver(answers);
    }

    fn deliver(&self, answers: Vec<Answer>) {
        for Answer { to, outcome } in answers {
            if let Some(link) = self.conns.get(&to.session).and_then(|c| c.link.as_ref()) {
                link.tell(WorkerRequest::Coordinated { id: to.id, outcome });
            }
        }
    }

    fn answer(&self, to: Ticket, outcome: CoordOutcome) {
        self.deliver(vec![Answer { to, outcome }]);
    }

    /// Runs `work` as a task whose outcome answers `to`.
    fn task<F>(&self, to: Ticket, work: F)
    where
        F: Future<Output = (CoordOutcome, Option<(SessionId, TurnId)>)> + Send + 'static,
    {
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let (outcome, delivered) = work.await;
            let _ = msgs.send(Msg::Answer {
                to,
                outcome,
                delivered,
            });
        });
    }

    // ------------------------------------------------------------ sessions

    fn session(&mut self, ticket: Ticket, request: SessionRequest) {
        let Some(root) = self.root_of(ticket.session) else {
            self.answer(
                ticket,
                CoordOutcome::Refused("this session's origin is not known yet; retry".to_owned()),
            );
            return;
        };
        let outcome = match request {
            SessionRequest::Spawn(spawn) => self.spawn(ticket, root, spawn),
            SessionRequest::Send {
                target,
                prompt,
                steering,
            } => self.send(ticket, root, target, prompt, steering),
            SessionRequest::Wait {
                target,
                until,
                wake_on_blocked,
            } => self.wait(ticket, root, target, until, wake_on_blocked),
            SessionRequest::Read { target, view } => {
                self.target(root, target).map(|(target, m)| {
                    let (store, workspace) = (self.root.clone(), m.workspace.clone());
                    self.task(ticket, async move {
                        let outcome = match collab::read(&store, target, &workspace, view).await {
                            Ok(read) => CoordOutcome::Read(read),
                            Err(why) => CoordOutcome::Refused(why),
                        };
                        (outcome, None)
                    });
                })
            }
            SessionRequest::List { host } => self.list(ticket, root, host.as_deref()),
            SessionRequest::Cancel { target } => {
                self.target(root, target).and_then(|(target, _)| {
                    let link = self
                        .link(target)
                        .cloned()
                        .ok_or("the session is not running")?;
                    self.task(ticket, async move {
                        let outcome = match collab::abort(&link).await {
                            Ok(()) => CoordOutcome::Cancelled,
                            Err(why) => CoordOutcome::Refused(why),
                        };
                        (outcome, None)
                    });
                    Ok(())
                })
            }
        };
        if let Err(why) = outcome {
            self.answer(ticket, CoordOutcome::Refused(why));
        }
    }

    /// Whether `name` (a host ID or label) is this host.
    fn is_me(&self, name: &str) -> bool {
        name == hex(&self.host.0)
    }

    /// A session of the caller's tree on this host.
    fn target(&self, root: SessionRef, target: SessionRef) -> Result<(SessionId, &Member), String> {
        if target.host != self.host {
            return Err(format!(
                "host {} is not in this host's Trust Ring",
                hex(&target.host.0)
            ));
        }
        self.members
            .get(&target.session)
            .filter(|_| self.root_of(target.session) == Some(root))
            .map(|m| (target.session, m))
            .ok_or_else(|| format!("no session {} in your collaboration tree", target.text()))
    }

    /// Sessions of the tree alive here, or about to be.
    fn alive_in_tree(&self, root: SessionRef) -> usize {
        let alive = |s: &SessionId| {
            self.conns.contains_key(s)
                || self.unresponsive.contains_key(s)
                || self.spawning.contains_key(s)
        };
        let members = self
            .members
            .keys()
            .filter(|s| alive(s) && self.root_of(**s) == Some(root));
        let unknown = self
            .spawning
            .iter()
            .filter(|(s, p)| !self.members.contains_key(s) && p.root == root);
        members.count() + unknown.count()
    }

    fn spawn(&mut self, ticket: Ticket, root: SessionRef, spawn: Spawn) -> Result<(), String> {
        let caller = self.members.get(&ticket.session).ok_or("unknown caller")?;
        let remaining = caller
            .budget
            .map_or(SpawnBudget::ROOT_DEPTH, |b| b.remaining_depth);
        if remaining == 0 {
            return Err(format!(
                "the spawn budget is used up: a tree is at most {} levels deep",
                SpawnBudget::ROOT_DEPTH
            ));
        }
        if let Some(host) = &spawn.target_host
            && !self.is_me(host)
        {
            return Err(format!("no host {host} in this host's Trust Ring"));
        }
        if self.alive_in_tree(root) >= TREE_QUOTA {
            return Err(format!(
                "your collaboration tree already has {TREE_QUOTA} live sessions on this host"
            ));
        }
        let agent = self.config.agents.get(&spawn.agent).ok_or_else(|| {
            let known: Vec<&str> = self.config.agents.keys().map(String::as_str).collect();
            format!(
                "no agent {} on this host; it has: {}",
                spawn.agent,
                known.join(", ")
            )
        })?;
        let source = self.source(&caller.workspace, &spawn)?;
        let mode = match (&spawn.mode, spawn.workspace) {
            (Some(mode), _) => Some(collab::Mode::Required(mode.clone())),
            (None, WorkspaceMode::Snapshot) => agent.read_only_mode.clone().map(collab::Mode::Hint),
            (None, _) => None,
        };
        let now_ms = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        let session = SessionId::from_v7(now_ms, random());
        let launch = Launch {
            root: self.root.path().to_owned(),
            session,
            agent: spawn.agent.clone(),
            command: agent.command.clone(),
            parent: self.me(ticket.session),
            budget: SpawnBudget {
                remaining_depth: remaining - 1,
                root,
            },
            hc: self.config.terminal.hc.clone(),
        };
        let plan = Plan {
            session,
            mode: spawn.workspace,
            source,
            base: spawn.base.clone(),
        };
        self.spawning.insert(
            session,
            Spawning {
                ticket,
                prompt: spawn.prompt,
                mode,
                prompt_id: PromptId(random()),
                root,
                deadline: Instant::now() + LAUNCH_TIMEOUT,
            },
        );
        self.launch(launch, plan);
        Ok(())
    }

    /// Where a spawn's workspace comes from: a worktree's repository, else
    /// the parent's workspace.
    fn source(&self, parent: &Workspace, spawn: &Spawn) -> Result<PathBuf, String> {
        let parent_dir = PathBuf::from(&parent.path);
        match spawn.workspace {
            WorkspaceMode::Worktree => match &spawn.repo {
                Some(name) => self.config.repo(name).ok_or_else(|| {
                    format!("no repository {name}: not an alias here, nor an absolute path")
                }),
                None => Ok(parent_dir),
            },
            WorkspaceMode::Direct | WorkspaceMode::Snapshot => {
                if spawn.repo.is_some() || spawn.base.is_some() {
                    return Err("repo and base go with a worktree".to_owned());
                }
                Ok(parent_dir)
            }
        }
    }

    /// Makes the workspace and starts the worker, off the daemon's loop.
    fn launch(&self, launch: Launch, plan: Plan) {
        let session = plan.session;
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let started = tokio::task::spawn_blocking(move || {
                let workspace = launch::prepare(&launch.root, &plan)?;
                launch::start(&launch, &workspace)
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
            match started {
                Ok(mut child) => {
                    let _ = msgs.send(Msg::Launched {
                        session,
                        result: Ok(()),
                    });
                    // Reaped here; the worker itself lives on regardless.
                    let status = child
                        .wait()
                        .await
                        .map_or_else(|e| e.to_string(), |s| s.to_string());
                    let _ = msgs.send(Msg::Exited { session, status });
                }
                Err(why) => {
                    let _ = msgs.send(Msg::Launched {
                        session,
                        result: Err(why),
                    });
                }
            }
        });
    }

    fn spawn_failed(&mut self, session: SessionId, why: &str) {
        if let Some(spawning) = self.spawning.remove(&session) {
            self.answer(
                spawning.ticket,
                CoordOutcome::Refused(format!(
                    "could not start {}: {why}",
                    self.me(session).text()
                )),
            );
        }
    }

    /// A spawned worker is up: its first turn.
    fn started(&mut self, session: SessionId) {
        let Some(spawning) = self.spawning.remove(&session) else {
            return;
        };
        let Some(link) = self.link(session).cloned() else {
            return;
        };
        let me = self.me(session);
        self.task(spawning.ticket, async move {
            match collab::start(&link, spawning.mode, &spawning.prompt, spawning.prompt_id).await {
                Ok(turn) => (
                    CoordOutcome::Spawned { session: me, turn },
                    Some((session, turn)),
                ),
                Err(why) => (
                    CoordOutcome::Refused(format!("{} started, but {why}", me.text())),
                    None,
                ),
            }
        });
    }

    fn send(
        &self,
        ticket: Ticket,
        root: SessionRef,
        target: SessionRef,
        prompt: String,
        steering: bool,
    ) -> Result<(), String> {
        let (target, _) = self.target(root, target)?;
        let link = self
            .link(target)
            .cloned()
            .ok_or("the session is not running")?;
        let id = PromptId(random());
        self.task(ticket, async move {
            match collab::send(&link, &prompt, steering, id).await {
                Ok(delivery) => {
                    let turn = match delivery {
                        core_schema::collab::Delivery::Started(t)
                        | core_schema::collab::Delivery::Queued(t)
                        | core_schema::collab::Delivery::Steered(t)
                        | core_schema::collab::Delivery::SteerQueued(t) => t,
                    };
                    (CoordOutcome::Sent(delivery), Some((target, turn)))
                }
                Err(why) => (CoordOutcome::Refused(why), None),
            }
        });
        Ok(())
    }

    fn wait(
        &mut self,
        ticket: Ticket,
        root: SessionRef,
        target: SessionRef,
        until: WaitUntil,
        wake_on_blocked: bool,
    ) -> Result<(), String> {
        let (target, _) = self.target(root, target)?;
        let until = match until {
            WaitUntil::Turn(Some(turn)) => Until::Turn(turn),
            WaitUntil::Turn(None) => Until::Turn(
                *self
                    .delivered
                    .get(&(ticket.session, target))
                    .ok_or("you have sent it nothing yet; name the turn to wait for")?,
            ),
            WaitUntil::Idle => Until::Idle,
        };
        if let Err(deadlock) = self.arbiter.wait_for_session(ticket, target) {
            self.answer(ticket, deadlock);
            return Ok(());
        }
        self.waits.insert(
            ticket,
            Wait {
                target,
                until,
                wake_on_blocked,
            },
        );
        self.check(ticket);
        Ok(())
    }

    /// Checks one wait against its target's state.
    fn check(&self, ticket: Ticket) {
        let Some(wait) = self.waits.get(&ticket) else {
            return;
        };
        let link = self.link(wait.target).cloned();
        let gone = !self.conns.contains_key(&wait.target)
            && !self.unresponsive.contains_key(&wait.target)
            && !self.spawning.contains_key(&wait.target);
        let (root, target, until, wake) = (
            self.root.clone(),
            wait.target,
            wait.until,
            wait.wake_on_blocked,
        );
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let result = collab::check(&root, target, link.as_ref(), until, wake, gone).await;
            let _ = msgs.send(Msg::WaitChecked { ticket, result });
        });
    }

    /// Checks every wait on `target`.
    fn recheck(&self, target: SessionId) {
        for (ticket, wait) in &self.waits {
            if wait.target == target {
                self.check(*ticket);
            }
        }
    }

    fn list(&self, ticket: Ticket, root: SessionRef, host: Option<&str>) -> Result<(), String> {
        if let Some(host) = host
            && !self.is_me(host)
        {
            return Err(format!("no host {host} in this host's Trust Ring"));
        }
        let members: Vec<(SessionId, Member, Liveness, Option<Link>)> = self
            .members
            .iter()
            .filter(|(s, _)| self.root_of(**s) == Some(root))
            .map(|(s, m)| {
                let liveness = if self.conns.get(s).is_some_and(|c| c.heard) {
                    Liveness::Live
                } else if self.unresponsive.contains_key(s) {
                    Liveness::Unresponsive
                } else {
                    Liveness::Dead
                };
                (*s, m.clone(), liveness, self.link(*s).cloned())
            })
            .collect();
        let host = self.host;
        self.task(ticket, async move {
            let mut sessions = Vec::new();
            for (session, member, liveness, link) in members {
                let status = match &link {
                    Some(link) => collab::status(link).await.ok(),
                    None => None,
                };
                sessions.push(SessionSummary {
                    session: SessionRef { host, session },
                    parent: member.parent,
                    agent: member.agent,
                    liveness,
                    running: status.as_ref().and_then(|s| s.running),
                    approvals: status
                        .as_ref()
                        .map_or(0, |s| u32::try_from(s.approvals.len()).unwrap_or(u32::MAX)),
                });
            }
            (CoordOutcome::Sessions(sessions), None)
        });
        Ok(())
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}
