//! This device as a node of the Tailnet (design §4): listening only on its
//! Tailscale addresses, authorizing every inbound connection with `WhoIs`,
//! grouping links, and closing a peer's links within a second of it losing
//! its place.
//!
//! - `status` is read on every message of the IPN bus and every [`POLL`]
//!   whatever the bus does: one that cannot be watched is watched again
//!   meanwhile, and the roster stays current.
//! - This node's own name and addresses are followed as the rest: its
//!   listeners bind a new address before letting go of one it lost.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use core_ports::{PathKind, PortError, PortResult};
use core_schema::codec;
use core_schema::control::PeerRole;
use core_schema::ids::DeviceId;
use core_schema::net::{Channel, ChannelBind, CloseReason, ConnEpoch, LinkKind, PrimaryReady};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use crate::dial::DialError;
use crate::identity::{Peer, TailnetConfig};
use crate::link::{LinkConfig, Shared, TcpLink};
use crate::localapi::http::HttpApi;
use crate::localapi::{ApiError, Bus, LocalApi, Status};
use crate::wire::{self, Wire};

/// Collie hosts listen here, every one on the same port: hosts find each
/// other in the Tailnet's list, which carries no port. It sits below every
/// ephemeral range a host may hand out (Linux 32768–60999, Windows
/// 49152–65535, and the range WSL's mirrored networking reserves on
/// Windows, 40000s), so an outgoing connection never takes it first. A
/// host in a mirrored WSL shares the port with Windows: WSL's
/// `ignoredPorts` leaves it to Linux (`collie doctor` says how).
pub const COLLIE_PORT: u16 = 27_310;

/// How often `status` is read even without a bus message: the path to a
/// peer changes without one.
pub(crate) const POLL: Duration = Duration::from_secs(5);
/// How long to wait before retrying the LocalAPI.
const RETRY: Duration = Duration::from_secs(1);
/// The first wait after an accept error, doubling up to the last while
/// errors go on.
const ACCEPT_PAUSE_FIRST: Duration = Duration::from_millis(50);
const ACCEPT_PAUSE_MAX: Duration = Duration::from_secs(1);

enum Api {
    Http(HttpApi),
    #[cfg(any(test, feature = "fake"))]
    Mem(crate::fake::MemApi),
}

enum AnyBus {
    Http(crate::localapi::http::HttpBus),
    #[cfg(any(test, feature = "fake"))]
    Mem(crate::fake::MemBus),
}

impl Api {
    async fn status(&self) -> Result<Status, ApiError> {
        match self {
            Self::Http(api) => api.status().await,
            #[cfg(any(test, feature = "fake"))]
            Self::Mem(api) => api.status().await,
        }
    }

    async fn whois(&self, addr: SocketAddr) -> Result<Option<crate::localapi::WhoIs>, ApiError> {
        match self {
            Self::Http(api) => api.whois(addr).await,
            #[cfg(any(test, feature = "fake"))]
            Self::Mem(api) => api.whois(addr).await,
        }
    }

    async fn watch(&self) -> Result<AnyBus, ApiError> {
        Ok(match self {
            Self::Http(api) => AnyBus::Http(api.watch().await?),
            #[cfg(any(test, feature = "fake"))]
            Self::Mem(api) => AnyBus::Mem(api.watch().await?),
        })
    }
}

impl AnyBus {
    async fn changed(&mut self) -> Result<(), ApiError> {
        match self {
            Self::Http(bus) => bus.changed().await,
            #[cfg(any(test, feature = "fake"))]
            Self::Mem(bus) => bus.changed().await,
        }
    }
}

/// Every other device of the Tailnet in a Collie role, and how the
/// network reaches it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roster {
    pub peers: BTreeMap<DeviceId, Peer>,
    pub paths: BTreeMap<DeviceId, PathKind>,
}

struct Inner {
    api: Api,
    config: TailnetConfig,
    link: LinkConfig,
    /// This device, as `status` last said.
    me: watch::Sender<Peer>,
    roster: watch::Sender<Roster>,
    /// What is live per device, and the role it was admitted in.
    /// Every link, to end when its peer loses its place.
    live: Mutex<Vec<(DeviceId, PeerRole, Weak<Shared>)>>,
    epochs: AtomicU64,
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// This device's node. Clones share it; the last one stops watching.
#[derive(Clone)]
pub struct Tailnet {
    inner: Arc<Inner>,
    _watch: Arc<AbortOnDrop>,
}

impl std::fmt::Debug for Tailnet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tailnet")
            .field("me", &*self.inner.me.borrow())
            .finish_non_exhaustive()
    }
}

/// Why the node could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Api(#[from] ApiError),
    /// This device does not play the role the process needs.
    #[error("this device is not a Collie {expected:?} in the Tailnet: {why}")]
    WrongRole { expected: PeerRole, why: String },
}

impl Tailnet {
    /// Waits until tailscaled is running, checks that this device plays
    /// `role`, and starts watching the Tailnet.
    ///
    /// # Errors
    /// See [`StartError`]. Retries while tailscaled is unreachable or not
    /// yet running; callers bound the wait.
    pub async fn start(
        config: TailnetConfig,
        role: PeerRole,
        link: LinkConfig,
    ) -> Result<Self, StartError> {
        let api = Api::Http(HttpApi::new(config.localapi.clone()));
        Self::start_with(api, config, role, link).await
    }

    /// As [`Tailnet::start`], as node `stable_id` of a fake Tailnet.
    ///
    /// # Errors
    /// See [`StartError`].
    #[cfg(any(test, feature = "fake"))]
    pub async fn start_fake(
        net: &crate::fake::FakeTailnet,
        stable_id: &str,
        config: TailnetConfig,
        role: PeerRole,
        link: LinkConfig,
    ) -> Result<Self, StartError> {
        Self::start_with(Api::Mem(net.api(stable_id)), config, role, link).await
    }

    async fn start_with(
        api: Api,
        config: TailnetConfig,
        role: PeerRole,
        link: LinkConfig,
    ) -> Result<Self, StartError> {
        let status = loop {
            match api.status().await {
                Ok(status) if status.backend_state == "Running" => break status,
                Ok(_) | Err(ApiError::Unreachable(_)) => tokio::time::sleep(RETRY).await,
                Err(e) => return Err(e.into()),
            }
        };
        let wrong = |why: &str| StartError::WrongRole {
            expected: role,
            why: why.to_owned(),
        };
        let me = status.self_.as_ref().ok_or_else(|| wrong("no Self"))?;
        let me = config
            .peer_of_status(me)
            .ok_or_else(|| wrong("its tags or user give it no role"))?;
        if me.role != role {
            return Err(wrong(&format!("it is a {:?}", me.role)));
        }
        let inner = Arc::new(Inner {
            api,
            config,
            link,
            me: watch::Sender::new(me),
            roster: watch::Sender::new(Roster::default()),
            live: Mutex::new(Vec::new()),
            epochs: AtomicU64::new(0),
        });
        inner.refresh(&status);
        let task = tokio::spawn(watch_tailnet(Arc::downgrade(&inner)));
        Ok(Self {
            inner,
            _watch: Arc::new(AbortOnDrop(task.abort_handle())),
        })
    }

    /// This device, as the network says now.
    #[must_use]
    pub fn me(&self) -> Peer {
        self.inner.me.borrow().clone()
    }

    /// This device, updated as its name or addresses change.
    #[must_use]
    pub fn me_changes(&self) -> watch::Receiver<Peer> {
        self.inner.me.subscribe()
    }

    /// The other devices in Collie roles, updated as the Tailnet changes.
    #[must_use]
    pub fn roster(&self) -> watch::Receiver<Roster> {
        self.inner.roster.subscribe()
    }

    /// Listens for links on `port` of this device's Tailscale addresses,
    /// from peers in one of `roles`; as the addresses change, on the new
    /// ones, a new one bound before one lost is let go of.
    ///
    /// # Errors
    /// An address it has now cannot be bound.
    pub async fn listen(&self, port: u16, roles: &[PeerRole]) -> io::Result<Listener> {
        let (tx, rx) = mpsc::channel(16);
        let accept = Accept {
            inner: Arc::clone(&self.inner),
            roles: roles.to_vec(),
            tx,
            pending: Arc::new(Mutex::new(HashMap::new())),
        };
        let mut me = self.inner.me.subscribe();
        let first = me.borrow_and_update().addrs.clone();
        if first.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "this device has no Tailscale address",
            ));
        }
        let mut listening = BTreeMap::new();
        for ip in first {
            let listener = TcpListener::bind(SocketAddr::new(ip, port)).await?;
            listening.insert(ip, accept.start(listener));
        }
        let (bound, bound_rx) = watch::channel(addrs_of(&listening, port));
        let task = tokio::spawn(follow_addrs(me, port, accept, listening, bound));
        Ok(Listener {
            rx,
            bound: bound_rx,
            _follow: AbortOnDrop(task.abort_handle()),
        })
    }

    /// Who is at `addr`, if it plays `expected`.
    async fn vet(&self, addr: SocketAddr, expected: PeerRole) -> Result<Peer, DialError> {
        let node = self
            .inner
            .api
            .whois(addr)
            .await?
            .ok_or_else(|| DialError::Unauthorized(format!("{expected:?} (no node there)")))?;
        let peer = self
            .inner
            .config
            .peer_of_whois(&node.node)
            .filter(|p| p.role == expected)
            .ok_or_else(|| DialError::Unauthorized(format!("{expected:?}")))?;
        Ok(peer)
    }

    fn local_for(&self, addr: SocketAddr) -> Option<IpAddr> {
        self.inner
            .me
            .borrow()
            .addrs
            .iter()
            .copied()
            .find(|ip| ip.is_ipv4() == addr.is_ipv4())
    }

    /// Dials a link to the host at `addr`, after checking with the
    /// network that it is one.
    ///
    /// # Errors
    /// See [`DialError`].
    pub async fn dial(&self, addr: SocketAddr) -> Result<(TcpLink, Peer), DialError> {
        let peer = self.vet(addr, PeerRole::Host).await?;
        let options = crate::DialOptions {
            bind: self.local_for(addr),
            link: self.inner.link,
        };
        let link = crate::dial(addr, &options).await?;
        if link.shared().remote() != peer.id {
            return Err(DialError::Protocol(format!(
                "{} answered for {}",
                link.shared().remote(),
                peer.id
            )));
        }
        self.inner
            .register(peer.id, peer.role, Arc::downgrade(link.shared()));
        Ok((link, peer))
    }
}

impl Inner {
    fn register(&self, id: DeviceId, role: PeerRole, link: Weak<Shared>) {
        if let Some(shared) = link.upgrade() {
            shared.set_kind(self.roster.borrow().paths.get(&id).cloned());
        }
        let mut all = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(_, _, l)| l.upgrade().is_some_and(|s| !s.ended()));
        all.push((id, role, link));
    }

    /// Takes in a new `status`: this device's name and addresses, the
    /// roster, the paths, and the end of everything whose peer lost its
    /// place.
    fn refresh(&self, status: &Status) {
        if let Some(me) = status
            .self_
            .as_ref()
            .and_then(|me| self.config.peer_of_status(me))
        {
            self.me.send_if_modified(|was| {
                let changed = me.id == was.id && (me.label != was.label || me.addrs != was.addrs);
                if changed {
                    was.label = me.label;
                    was.addrs = me.addrs;
                }
                changed
            });
        }
        let mut roster = Roster::default();
        for peer in status.peer.iter().flat_map(|p| p.values()) {
            if let Some(found) = self.config.peer_of_status(peer) {
                let kind = if peer.cur_addr.is_empty() {
                    PathKind::Relay {
                        region: peer.relay.clone(),
                    }
                } else {
                    PathKind::Direct
                };
                roster.paths.insert(found.id, kind);
                roster.peers.insert(found.id, found);
            }
        }
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        live.retain(|(id, role, l)| {
            let keep = roster.peers.get(id).is_some_and(|p| p.role == *role);
            let Some(shared) = l.upgrade() else {
                return false;
            };
            if !keep {
                shared.close(CloseReason::Removed);
                return false;
            }
            shared.set_kind(roster.paths.get(id).cloned());
            !shared.ended()
        });
        drop(live);
        self.roster.send_if_modified(|current| {
            let changed = *current != roster;
            *current = roster;
            changed
        });
    }
}

/// Reads `status` on every message of the bus and every [`POLL`] in any
/// case, watching the bus again [`RETRY`] after it failed.
async fn watch_tailnet(inner: Weak<Inner>) {
    let mut bus = None;
    loop {
        let Some(node) = inner.upgrade() else {
            return;
        };
        if bus.is_none() {
            bus = node.api.watch().await.ok();
        }
        drop(node);
        match &mut bus {
            Some(watching) => {
                let changed = tokio::time::timeout(POLL, watching.changed()).await;
                if matches!(changed, Ok(Err(_))) {
                    bus = None;
                }
            }
            None => tokio::time::sleep(RETRY.min(POLL)).await,
        }
        let Some(node) = inner.upgrade() else {
            return;
        };
        if let Ok(status) = node.api.status().await {
            node.refresh(&status);
        }
    }
}

/// A group being bound.
struct Pending {
    peer: Peer,
    kind: LinkKind,
    /// By [`Channel`], so a slot not in `kind` stays empty.
    conns: [Option<TcpStream>; 4],
}

impl Pending {
    fn complete(&self) -> bool {
        self.kind
            .channels()
            .iter()
            .all(|c| self.conns[crate::link::index(*c)].is_some())
    }

    /// The connections in the order of the kind's channels.
    fn into_conns(mut self) -> Vec<TcpStream> {
        self.kind
            .channels()
            .iter()
            .filter_map(|c| self.conns[crate::link::index(*c)].take())
            .collect()
    }
}

/// The channels a link with this peer has: who dials decides, and only
/// clients dial for every channel; hosts dial each other to collaborate.
fn kind_for(dialer: PeerRole) -> LinkKind {
    match dialer {
        PeerRole::Client => LinkKind::ClientHost,
        PeerRole::Host => LinkKind::HostHost,
    }
}

type Groups = Arc<Mutex<HashMap<ConnEpoch, Pending>>>;

/// Hello, bind and `WhoIs` for one inbound connection, and the group it
/// completes, if any.
async fn admit(
    inner: Arc<Inner>,
    roles: Vec<PeerRole>,
    mut stream: TcpStream,
    from: SocketAddr,
    pending: Groups,
    links: mpsc::Sender<(TcpLink, Peer)>,
) {
    let config = inner.link;
    let handshake = async {
        wire::exchange(&mut stream, &core_schema::WIRE_HASH)
            .await
            .ok()?;
        let Ok(Some(Wire::Frame(frame))) = wire::read(&mut stream).await else {
            return None;
        };
        codec::decode::<ChannelBind>(&frame).ok()
    };
    let Ok(Some(bind)) = tokio::time::timeout(config.connect_timeout, handshake).await else {
        return;
    };
    let peer = match inner.api.whois(from).await {
        Ok(Some(node)) => inner
            .config
            .peer_of_whois(&node.node)
            .filter(|p| roles.contains(&p.role)),
        _ => None,
    };
    let Some(peer) = peer else {
        let _ = wire::write_close(&mut stream, CloseReason::Unauthorized).await;
        return;
    };
    let complete = match bind {
        ChannelBind::Primary => open_group(&inner, peer, stream, &pending).await,
        ChannelBind::Secondary {
            conn_epoch,
            channel,
        } => join_group(peer, stream, conn_epoch, channel, &pending)
            .await
            .map(|group| (conn_epoch, group)),
    };
    if let Some((epoch, group)) = complete {
        let (peer, kind) = (group.peer.clone(), group.kind);
        let link = TcpLink::start(peer.id, epoch, kind, group.into_conns(), config);
        inner.register(peer.id, peer.role, Arc::downgrade(link.shared()));
        let _ = links.send((link, peer)).await;
    }
}

/// A Primary opens a group under a new epoch, of the kind the dialer's
/// role calls for. A group of Control alone is complete at once; one still
/// incomplete when the group timeout runs out is closed whole.
async fn open_group(
    inner: &Inner,
    peer: Peer,
    mut stream: TcpStream,
    pending: &Groups,
) -> Option<(ConnEpoch, Pending)> {
    let epoch = ConnEpoch(inner.epochs.fetch_add(1, Ordering::Relaxed) + 1);
    let kind = kind_for(peer.role);
    let ready = PrimaryReady {
        conn_epoch: epoch,
        acceptor: inner.me.borrow().id,
        kind,
    };
    if stream.set_nodelay(true).is_err()
        || wire::write_frame(&mut stream, &codec::encode(&ready))
            .await
            .is_err()
    {
        return None;
    }
    let group = Pending {
        peer,
        kind,
        conns: [Some(stream), None, None, None],
    };
    if group.complete() {
        return Some((epoch, group));
    }
    pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(epoch, group);
    tokio::time::sleep(inner.link.group_timeout).await;
    let late = pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&epoch);
    for mut conn in late.into_iter().flat_map(|p| p.conns).flatten() {
        let _ = wire::write_close(&mut conn, CloseReason::Protocol).await;
    }
    None
}

/// A Secondary takes its place in the group of `conn_epoch`: the group,
/// if it is complete now. One that does not belong there is closed.
async fn join_group(
    peer: Peer,
    stream: TcpStream,
    conn_epoch: ConnEpoch,
    channel: Channel,
    pending: &Groups,
) -> Option<Pending> {
    let slot = crate::link::index(channel);
    let fits = channel != Channel::Control && stream.set_nodelay(channel.interactive()).is_ok();
    // `Err` hands the connection back: it does not belong.
    let complete: Result<Option<Pending>, TcpStream> = {
        let mut groups = pending.lock().unwrap_or_else(PoisonError::into_inner);
        match groups.get_mut(&conn_epoch) {
            Some(group)
                if fits
                    && group.kind.has(channel)
                    && group.peer.id == peer.id
                    && group.conns[slot].is_none() =>
            {
                group.conns[slot] = Some(stream);
                if group.complete() {
                    Ok(groups.remove(&conn_epoch))
                } else {
                    Ok(None)
                }
            }
            _ => Err(stream),
        }
    };
    match complete {
        Ok(complete) => complete,
        Err(mut stream) => {
            let _ = wire::write_close(&mut stream, CloseReason::Protocol).await;
            None
        }
    }
}

/// Links as peers complete them.
pub struct Listener {
    rx: mpsc::Receiver<(TcpLink, Peer)>,
    bound: watch::Receiver<Vec<SocketAddr>>,
    _follow: AbortOnDrop,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener")
            .field("bound", &*self.bound.borrow())
            .finish_non_exhaustive()
    }
}

/// What every listener of a node hands its connections to.
struct Accept {
    inner: Arc<Inner>,
    roles: Vec<PeerRole>,
    tx: mpsc::Sender<(TcpLink, Peer)>,
    pending: Groups,
}

impl Accept {
    /// Accepts on `listener` until what this returns is dropped.
    fn start(&self, listener: TcpListener) -> AbortOnDrop {
        let (inner, roles) = (Arc::clone(&self.inner), self.roles.clone());
        let (tx, pending) = (self.tx.clone(), Arc::clone(&self.pending));
        let task = tokio::spawn(async move {
            let mut pause = ACCEPT_PAUSE_FIRST;
            loop {
                // An accept error belongs to that one connection or to a
                // passing shortage (descriptors, buffers), never to the
                // listener: ending here would leave the host deaf for
                // good. Wait instead, longer while it lasts.
                let Ok((stream, from)) = listener.accept().await else {
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(ACCEPT_PAUSE_MAX);
                    continue;
                };
                pause = ACCEPT_PAUSE_FIRST;
                tokio::spawn(admit(
                    Arc::clone(&inner),
                    roles.clone(),
                    stream,
                    from,
                    Arc::clone(&pending),
                    tx.clone(),
                ));
            }
        });
        AbortOnDrop(task.abort_handle())
    }
}

fn addrs_of(listening: &BTreeMap<IpAddr, AbortOnDrop>, port: u16) -> Vec<SocketAddr> {
    listening
        .keys()
        .map(|ip| SocketAddr::new(*ip, port))
        .collect()
}

/// Keeps a listener on `port` of every address this device has: a new
/// one is bound, every [`RETRY`] until it is, before one lost is let go
/// of. `bound` says where it listens.
async fn follow_addrs(
    mut me: watch::Receiver<Peer>,
    port: u16,
    accept: Accept,
    mut listening: BTreeMap<IpAddr, AbortOnDrop>,
    bound: watch::Sender<Vec<SocketAddr>>,
) {
    loop {
        let wanted: Vec<IpAddr> = me.borrow_and_update().addrs.clone();
        let mut unbound = false;
        for &ip in &wanted {
            if let Entry::Vacant(slot) = listening.entry(ip) {
                match TcpListener::bind(SocketAddr::new(ip, port)).await {
                    Ok(listener) => {
                        slot.insert(accept.start(listener));
                    }
                    Err(_) => unbound = true,
                }
            }
        }
        listening.retain(|ip, _| wanted.contains(ip));
        bound.send_if_modified(|was| {
            let now = addrs_of(&listening, port);
            let changed = *was != now;
            *was = now;
            changed
        });
        let changed = if unbound {
            tokio::time::timeout(RETRY, me.changed())
                .await
                .unwrap_or(Ok(()))
        } else {
            me.changed().await
        };
        if changed.is_err() {
            return;
        }
    }
}

impl Listener {
    /// Where it listens, as that changes.
    #[must_use]
    pub fn bound(&self) -> watch::Receiver<Vec<SocketAddr>> {
        self.bound.clone()
    }

    /// The next complete link and who is on the other end.
    ///
    /// # Errors
    /// [`PortError::Closed`] once the listener stopped.
    pub async fn accept(&mut self) -> PortResult<(TcpLink, Peer)> {
        self.rx.recv().await.ok_or(PortError::Closed)
    }
}
