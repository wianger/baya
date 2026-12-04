//! The phone's engine (design §7, §9): links to every host it knows,
//! what each says on Ch0 (its sessions, approvals, agents and repos), the
//! sessions the phone has open (history through Bulk into `mirror.db`,
//! then Ch1, folded by core-reducer), and terminals over Ch2.
//!
//! One actor owns all of it; links feed it messages and it reports
//! [`Update`]s. It knows nothing of `UniFFI` or of how hosts are dialed: a
//! [`Dialer`] makes links, so tests run it against cockpitd in memory.

mod link;
mod sessions;
mod terms;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_ports::{CloseReason, Transport};
use core_schema::control::{
    Control, HostSession, KnownPeer, NewSession, Notice, PathKind, PeerRole, PendingApproval,
    PushRegistration, Reply, Request, SessionCommand,
};
use core_schema::event::Decision;
use core_schema::ids::{BlobHash, DeviceId, FenceEpoch, RequestId, SessionId, TermId, UnixMillis};
use core_schema::term::TermEntry;
use store_sqlite::{Mirror, PhoneHosts, PushKey};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

pub use sessions::{OpenSession, Phase};

use link::{Down, Linked, Verdict};

/// Changes are told at most this often.
const FLUSH_EVERY: Duration = Duration::from_millis(33);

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
    /// A host another host told about.
    Known { id: DeviceId, address: String },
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
    Delete {
        session: SessionId,
    },
    Search {
        query: String,
        limit: u32,
    },
    Resolve {
        session: SessionId,
        request_id: RequestId,
        fence_epoch: FenceEpoch,
        decision: Decision,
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
    /// Whether it took this phone's push registration, once it answered.
    pub push: Option<Result<(), String>>,
}

/// An address the user added that has not linked yet.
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
    /// Every approval waiting, on every host.
    Approvals(Vec<PendingApproval>),
    /// The answer to an [`Ask`].
    Answer { ticket: u64, reply: Reply },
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
    /// An attached terminal's screen.
    Screen {
        host: DeviceId,
        term: TermId,
        screen: Arc<core_reducer::Screen>,
    },
    /// A terminal can no longer be watched.
    Detached {
        host: DeviceId,
        term: TermId,
        why: String,
    },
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
}

/// What the engine is told.
pub(crate) enum Msg {
    // From the phone.
    AddHost(String),
    RemoveHost(String),
    PushToken(Option<String>),
    Ask {
        host: DeviceId,
        ticket: u64,
        ask: Ask,
    },
    AskWaiting {
        host: DeviceId,
        ask: Ask,
        reply: oneshot::Sender<Reply>,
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
    Term(terms::TermMsg),
    // From links.
    DialFailed {
        target: Target,
        failure: DialFailure,
    },
    Linked {
        target: Target,
        host: DeviceId,
        linked: Linked,
        decide: oneshot::Sender<Verdict>,
    },
    Unlinked {
        host: DeviceId,
        why: String,
    },
    Rtt {
        host: DeviceId,
        rtt: Duration,
    },
    Down {
        host: DeviceId,
        down: Down,
    },
    // From the engine itself.
    Synced(sessions::Synced),
    Flush,
}

/// The engine: drop it to stop every link.
pub struct Engine {
    msgs: mpsc::UnboundedSender<Msg>,
    task: AbortHandle,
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
    /// Starts linking to the hosts in `hosts`, reporting to `updates`. The
    /// push key is made on first use. Needs a Tokio runtime.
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
        Ok(Self { msgs, task })
    }

    fn send(&self, msg: Msg) {
        let _ = self.msgs.send(msg);
    }

    /// Links to `address` (an IP address or a MagicDNS name) from now on.
    pub fn add_host(&self, address: String) {
        self.send(Msg::AddHost(address));
    }

    /// Stops linking to `address`.
    pub fn remove_host(&self, address: String) {
        self.send(Msg::RemoveHost(address));
    }

    /// The push token every host registers this phone with; `None` stops
    /// registering.
    pub fn set_push_token(&self, token: Option<String>) {
        self.send(Msg::PushToken(token));
    }

    /// Asks `host`; the answer comes as [`Update::Answer`] with `ticket`.
    pub fn ask(&self, host: DeviceId, ticket: u64, ask: Ask) {
        self.send(Msg::Ask { host, ticket, ask });
    }

    /// Asks `host`; the answer comes back here rather than as an
    /// [`Update`]. `Refused` when the host is not linked.
    #[must_use]
    pub fn ask_waiting(&self, host: DeviceId, ask: Ask) -> oneshot::Receiver<Reply> {
        let (reply, answer) = oneshot::channel();
        self.send(Msg::AskWaiting { host, ask, reply });
        answer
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

    /// Follows `host`'s terminal list.
    pub fn list_terms(&self, host: DeviceId) {
        self.send(Msg::Term(terms::TermMsg::List { host }));
    }

    /// Starts a terminal; the answer comes as [`Update::Ran`].
    pub fn run_term(&self, host: DeviceId, ticket: u64, spec: RunTerm) {
        self.send(Msg::Term(terms::TermMsg::Run { host, ticket, spec }));
    }

    /// Watches a terminal: [`Update::Screen`] until detached.
    pub fn attach(&self, host: DeviceId, term: TermId) {
        self.send(Msg::Term(terms::TermMsg::Attach { host, term }));
    }

    pub fn detach(&self, host: DeviceId, term: TermId) {
        self.send(Msg::Term(terms::TermMsg::Detach { host, term }));
    }

    /// Types into an attached terminal.
    pub fn input(&self, host: DeviceId, term: TermId, bytes: Vec<u8>) {
        self.send(Msg::Term(terms::TermMsg::Input { host, term, bytes }));
    }

    /// Gives an attached terminal this size.
    pub fn resize(&self, host: DeviceId, term: TermId, cols: u16, rows: u16) {
        self.send(Msg::Term(terms::TermMsg::Resize {
            host,
            term,
            cols,
            rows,
        }));
    }

    pub fn kill(&self, host: DeviceId, term: TermId) {
        self.send(Msg::Term(terms::TermMsg::Kill { host, term }));
    }
}

pub use terms::RunTerm;

/// What is known of a host while linked.
#[derive(Default)]
struct Host {
    label: Option<String>,
    address: String,
    link: Option<Linked>,
    path: Option<PathKind>,
    rtt: Option<Duration>,
    agents: Vec<String>,
    repos: Vec<String>,
    push: Option<Result<(), String>>,
    sessions: BTreeMap<SessionId, HostSession>,
}

/// What a Ch0 request was for.
enum Pending {
    Ask(u64),
    /// Someone waits for the reply itself.
    Wait(oneshot::Sender<Reply>),
    Push,
}

/// A new push key: a random X25519 secret and ID.
///
/// # Panics
/// The OS has no randomness.
#[must_use]
pub fn make_push_key() -> PushKey {
    let mut secret = [0; 32];
    let mut kid = [0; 8];
    getrandom::fill(&mut secret).expect("the OS provides randomness");
    getrandom::fill(&mut kid).expect("the OS provides randomness");
    PushKey { secret, kid }
}

/// The milliseconds since the Unix epoch.
fn now() -> UnixMillis {
    UnixMillis(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
    )
}

struct State<D: Dialer> {
    dialer: Arc<D>,
    store: PhoneHosts,
    mirror: Arc<Mutex<Mirror>>,
    updates: Box<dyn Fn(Update) + Send + Sync>,
    msgs: mpsc::UnboundedSender<Msg>,
    push_key: PushKey,
    push_token: Option<String>,
    seeds: BTreeSet<String>,
    /// Hosts and relays the Tailnet's hosts told about.
    known: BTreeMap<DeviceId, KnownPeer>,
    /// This device, as the hosts know it.
    me: Option<DeviceId>,
    targets: BTreeMap<Target, AbortHandle>,
    /// The host each linked target reached.
    reached: BTreeMap<Target, DeviceId>,
    failures: BTreeMap<String, DialFailure>,
    hosts: BTreeMap<DeviceId, Host>,
    /// Targets waiting for a host's link to end.
    waiting: BTreeMap<DeviceId, Vec<oneshot::Sender<()>>>,
    approvals: BTreeMap<(DeviceId, RequestId), PendingApproval>,
    next_request: u32,
    pending: BTreeMap<(DeviceId, u32), Pending>,
    sessions: sessions::Sessions,
    terms: terms::Terms,
    hosts_dirty: bool,
    approvals_dirty: bool,
    flushing: bool,
}

impl<D: Dialer> Drop for State<D> {
    fn drop(&mut self) {
        for task in self.targets.values() {
            task.abort();
        }
        for link in self.hosts.values().filter_map(|h| h.link.as_ref()) {
            (link.close)(CloseReason::Normal);
        }
    }
}

impl<D: Dialer> State<D> {
    fn new(
        dialer: Arc<D>,
        mut store: PhoneHosts,
        mirror: Mirror,
        updates: Box<dyn Fn(Update) + Send + Sync>,
        msgs: mpsc::UnboundedSender<Msg>,
    ) -> Result<Self, String> {
        let push_key = store.push_key(make_push_key).map_err(|e| e.to_string())?;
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
        Ok(Self {
            dialer,
            store,
            mirror: Arc::new(Mutex::new(mirror)),
            updates,
            msgs,
            push_key,
            push_token: None,
            seeds,
            known,
            me: None,
            targets: BTreeMap::new(),
            reached: BTreeMap::new(),
            failures: BTreeMap::new(),
            hosts: BTreeMap::new(),
            waiting: BTreeMap::new(),
            approvals: BTreeMap::new(),
            next_request: 0,
            pending: BTreeMap::new(),
            sessions: sessions::Sessions::default(),
            terms: terms::Terms::default(),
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
            Msg::AddHost(address) => {
                let address = address.trim().to_owned();
                if address.is_empty() || !self.seeds.insert(address.clone()) {
                    return;
                }
                if let Err(e) = self.store.add_seed(&address, now()) {
                    log(&format!("adding {address}: {e}"));
                }
                self.retarget();
                self.dirty_hosts();
            }
            Msg::RemoveHost(address) => {
                if !self.seeds.remove(&address) {
                    return;
                }
                if let Err(e) = self.store.remove_seed(&address) {
                    log(&format!("removing {address}: {e}"));
                }
                self.failures.remove(&address);
                self.retarget();
                self.dirty_hosts();
            }
            Msg::PushToken(token) => {
                self.push_token = token;
                let linked: Vec<DeviceId> = self
                    .hosts
                    .iter()
                    .filter(|(_, h)| h.link.is_some())
                    .map(|(id, _)| *id)
                    .collect();
                for host in linked {
                    self.register_push(host);
                }
            }
            Msg::Ask { host, ticket, ask } => self.ask(host, Pending::Ask(ticket), ask),
            Msg::AskWaiting { host, ask, reply } => self.ask(host, Pending::Wait(reply), ask),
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
            Msg::Term(msg) => self.term(msg),
            Msg::DialFailed { target, failure } => {
                if let Target::Seed(address) = target {
                    self.failures.insert(address, failure);
                    self.dirty_hosts();
                }
            }
            Msg::Linked {
                target,
                host,
                linked,
                decide,
            } => self.linked(target, host, linked, decide),
            Msg::Unlinked { host, why } => self.unlinked(host, &why),
            Msg::Rtt { host, rtt } => {
                if let Some(h) = self.hosts.get_mut(&host) {
                    h.rtt = Some(rtt);
                    self.dirty_hosts();
                }
            }
            Msg::Down { host, down } => match down {
                Down::Control(frame) => self.control(host, *frame),
                Down::Live(frame) => self.live(host, frame),
                Down::Bulk(frame) => self.bulk(host, frame),
                Down::Term(frame) => self.term_down(host, frame),
            },
            Msg::Synced(synced) => self.synced(synced),
            Msg::Flush => self.flush(),
        }
    }

    // ------------------------------------------------------------ targets

    /// Dials every seed and every known host, and nothing else.
    fn retarget(&mut self) {
        let mut wanted: BTreeSet<Target> = self.seeds.iter().cloned().map(Target::Seed).collect();
        // One link per host: a host reached through an address the user
        // added is followed through that address alone.
        for peer in self.known.values() {
            if peer.role == PeerRole::Host
                && !peer.addrs.iter().any(|a| self.seeds.contains(a))
                && let Some(address) = peer.addrs.first()
            {
                wanted.insert(Target::Known {
                    id: peer.id,
                    address: address.clone(),
                });
            }
        }
        let gone: Vec<Target> = self
            .targets
            .keys()
            .filter(|t| !wanted.contains(*t))
            .cloned()
            .collect();
        for target in gone {
            if let Some(task) = self.targets.remove(&target) {
                task.abort();
            }
            if let Some(host) = self.reached.remove(&target) {
                self.drop_link(host, "no longer wanted");
            }
        }
        for target in wanted {
            if !self.targets.contains_key(&target) {
                let task = tokio::spawn(link::follow(
                    self.dialer.clone(),
                    target.clone(),
                    self.msgs.clone(),
                ));
                self.targets.insert(target, task.abort_handle());
            }
        }
    }

    fn linked(
        &mut self,
        target: Target,
        host: DeviceId,
        linked: Linked,
        decide: oneshot::Sender<Verdict>,
    ) {
        if !self.targets.contains_key(&target) {
            let _ = decide.send(Verdict::Drop);
            return;
        }
        if self.hosts.get(&host).is_some_and(|h| h.link.is_some()) {
            let (free, freed) = oneshot::channel();
            self.waiting.entry(host).or_default().push(free);
            let _ = decide.send(Verdict::Duplicate(freed));
            return;
        }
        if decide.send(Verdict::Keep).is_err() {
            return;
        }
        let address = match &target {
            Target::Seed(address) | Target::Known { address, .. } => address.clone(),
        };
        if let Target::Seed(seed) = &target {
            self.failures.remove(seed);
        }
        self.reached.insert(target, host);
        let entry = self.hosts.entry(host).or_default();
        entry.address = address;
        entry.link = Some(linked);
        entry.path = None;
        entry.rtt = None;
        entry.push = None;
        self.register_push(host);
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
        for key in gone {
            let pending = self.pending.remove(&key);
            self.answer(
                pending,
                Reply::Refused("the link to the host ended".to_owned()),
            );
        }
        let before = self.approvals.len();
        self.approvals.retain(|(h, _), _| *h != host);
        if self.approvals.len() != before {
            self.dirty_approvals();
        }
        self.sessions_unlinked(host);
        self.terms_unlinked(host);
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

    /// Sends a request to `host`; what it was for comes back unless it was
    /// sent.
    fn request(
        &mut self,
        host: DeviceId,
        body: Request,
        pending: Pending,
    ) -> (bool, Option<Pending>) {
        let id = self.next_request.wrapping_add(1).max(1);
        let sent = self
            .link(host)
            .is_some_and(|link| link.control.send(Control::Request { id, body }).is_ok());
        if !sent {
            return (false, Some(pending));
        }
        self.next_request = id;
        self.pending.insert((host, id), pending);
        (true, None)
    }

    /// Answers whoever waits for a reply.
    fn answer(&self, pending: Option<Pending>, reply: Reply) {
        match pending {
            Some(Pending::Ask(ticket)) => self.tell(Update::Answer { ticket, reply }),
            Some(Pending::Wait(waiting)) => {
                let _ = waiting.send(reply);
            }
            Some(Pending::Push) | None => {}
        }
    }

    fn ask(&mut self, host: DeviceId, pending: Pending, ask: Ask) {
        let body = match ask {
            Ask::Create(new) => Request::Create(new),
            Ask::Command { session, command } => Request::Command { session, command },
            Ask::Resume { session } => Request::Resume { session },
            Ask::Delete { session } => Request::Delete { session },
            Ask::Search { query, limit } => Request::Search { query, limit },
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
        };
        let (sent, pending) = self.request(host, body, pending);
        if !sent {
            self.answer(pending, Reply::Refused(format!("{host} is not linked")));
        }
    }

    fn register_push(&mut self, host: DeviceId) {
        let Some(token) = self.push_token.clone() else {
            return;
        };
        let registration = PushRegistration {
            token,
            push_key: push_seal::public_key(&self.push_key.secret),
            kid: self.push_key.kid,
        };
        let _ = self.request(host, Request::RegisterPush(registration), Pending::Push);
    }

    fn control(&mut self, host: DeviceId, frame: Control) {
        match frame {
            Control::Reply { id, body } => match self.pending.remove(&(host, id)) {
                pending @ Some(Pending::Ask(_) | Pending::Wait(_)) => self.answer(pending, body),
                Some(Pending::Push) => {
                    if let Some(h) = self.hosts.get_mut(&host) {
                        h.push = Some(match body {
                            Reply::Registered => Ok(()),
                            Reply::Refused(why) => Err(why),
                            other => Err(format!("unexpected answer {other:?}")),
                        });
                        self.dirty_hosts();
                    }
                }
                None => {}
            },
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
                self.welcome(host, welcome.label, welcome.hosts);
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
            Notice::Sessions(all) => {
                let Some(h) = self.hosts.get_mut(&host) else {
                    return;
                };
                let now: BTreeMap<SessionId, HostSession> =
                    all.into_iter().map(|s| (s.id, s)).collect();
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
                h.sessions = now;
                if !upserted.is_empty() || !removed.is_empty() {
                    self.tell(Update::Sessions {
                        host,
                        upserted,
                        removed,
                    });
                }
            }
            Notice::Session(session) => {
                if let Some(h) = self.hosts.get_mut(&host) {
                    h.sessions.insert(session.id, session.clone());
                    self.session_changed(host, session.id, session.liveness);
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
        }
    }

    /// A host's word on the Tailnet: remembered, and every host in it
    /// dialed.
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
                    push: None,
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
                push: None,
            });
            if h.link.is_some() {
                state.address.clone_from(&h.address);
                state.linked = true;
                state.path.clone_from(&h.path);
                state.rtt = h.rtt;
                state.push.clone_from(&h.push);
            }
            state.agents.clone_from(&h.agents);
            state.repos.clone_from(&h.repos);
        }
        let reached: BTreeSet<&String> = self
            .reached
            .keys()
            .filter_map(|t| match t {
                Target::Seed(address) => Some(address),
                Target::Known { .. } => None,
            })
            .collect();
        let unreached = self
            .seeds
            .iter()
            .filter(|s| !reached.contains(s))
            .map(|address| Unreached {
                address: address.clone(),
                problem: self.failures.get(address).cloned(),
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
        eprintln!("cockpit-core: {message}");
    }
}
