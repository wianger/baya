//! This device as a node of the Tailnet (design §4): listening only on its
//! Tailscale addresses, authorizing every inbound connection with `WhoIs`,
//! grouping links, and closing a peer's links within a second of it losing
//! its place.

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
use core_schema::net::{Channel, ChannelBind, CloseReason, ConnEpoch, PrimaryReady};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::dial::{DialError, connect};
use crate::identity::{Peer, TailnetConfig};
use crate::link::{LinkConfig, Shared, TcpLink};
use crate::localapi::http::HttpApi;
use crate::localapi::{ApiError, Bus, LocalApi, Status};
use crate::push::PushStream;
use crate::wire::{self, Wire};

/// Cockpit hosts listen here. Both ports sit below every ephemeral range
/// a host may hand out (Linux 32768–60999, Windows 49152–65535, and the
/// range WSL's mirrored networking reserves on Windows, 40000s), so an
/// outgoing connection never takes them first.
pub const COCKPIT_PORT: u16 = 27_310;
/// The push relay listens here.
pub const PUSH_PORT: u16 = 27_311;

/// How often `status` is read even without a bus message: the path to a
/// peer changes without one.
const POLL: Duration = Duration::from_secs(5);
/// How long to wait before retrying the LocalAPI.
const RETRY: Duration = Duration::from_secs(1);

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

/// Every other device of the Tailnet in a Cockpit role, and how the
/// network reaches it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roster {
    pub peers: BTreeMap<DeviceId, Peer>,
    pub paths: BTreeMap<DeviceId, PathKind>,
}

/// Something live that ends when its peer loses its place.
enum Live {
    Link(Weak<Shared>),
    Push(Weak<watch::Sender<bool>>),
}

struct Inner {
    api: Api,
    config: TailnetConfig,
    link: LinkConfig,
    me: Peer,
    roster: watch::Sender<Roster>,
    /// What is live per device, and the role it was admitted in.
    live: Mutex<Vec<(DeviceId, PeerRole, Live)>>,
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
            .field("me", &self.inner.me)
            .finish_non_exhaustive()
    }
}

/// Why the node could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Api(#[from] ApiError),
    /// This device does not play the role the process needs.
    #[error("this device is not a Cockpit {expected:?} in the Tailnet: {why}")]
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
            me,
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

    /// This device.
    #[must_use]
    pub fn me(&self) -> &Peer {
        &self.inner.me
    }

    /// The other devices in Cockpit roles, updated as the Tailnet changes.
    #[must_use]
    pub fn roster(&self) -> watch::Receiver<Roster> {
        self.inner.roster.subscribe()
    }

    /// Listens for links on `port` of this device's Tailscale addresses,
    /// from peers in one of `roles`.
    ///
    /// # Errors
    /// An address cannot be bound.
    pub async fn listen(&self, port: u16, roles: &[PeerRole]) -> io::Result<Listener> {
        let (tx, rx) = mpsc::channel(16);
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let mut tasks = JoinSet::new();
        for listener in self.bind(port).await? {
            let inner = Arc::clone(&self.inner);
            let roles = roles.to_vec();
            let tx = tx.clone();
            let pending = Arc::clone(&pending);
            tasks.spawn(async move {
                while let Ok((stream, from)) = listener.accept().await {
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
        }
        Ok(Listener { rx, _tasks: tasks })
    }

    async fn bind(&self, port: u16) -> io::Result<Vec<TcpListener>> {
        let mut listeners = Vec::new();
        for ip in &self.inner.me.addrs {
            listeners.push(TcpListener::bind(SocketAddr::new(*ip, port)).await?);
        }
        if listeners.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "this device has no Tailscale address",
            ));
        }
        Ok(listeners)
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
        self.inner.register(
            peer.id,
            peer.role,
            Live::Link(Arc::downgrade(link.shared())),
        );
        Ok((link, peer))
    }

    /// Dials the push relay at `addr`.
    ///
    /// # Errors
    /// See [`DialError`].
    pub async fn dial_push(&self, addr: SocketAddr) -> Result<PushStream, DialError> {
        let peer = self.vet(addr, PeerRole::Relay).await?;
        let stream = tokio::time::timeout(
            self.inner.link.connect_timeout,
            connect(
                addr,
                self.local_for(addr),
                &core_schema::push::PUSH_SCHEMA_HASH,
                true,
            ),
        )
        .await
        .map_err(|_| DialError::Timeout)??;
        let (push, kill) = PushStream::new(stream);
        self.inner
            .register(peer.id, peer.role, Live::Push(Arc::downgrade(&kill)));
        Ok(push)
    }

    /// Listens for hosts' push connections on `port` of this device's
    /// Tailscale addresses.
    ///
    /// # Errors
    /// An address cannot be bound.
    pub async fn listen_push(&self, port: u16) -> io::Result<PushListener> {
        let (tx, rx) = mpsc::channel(16);
        let mut tasks = JoinSet::new();
        for listener in self.bind(port).await? {
            let inner = Arc::clone(&self.inner);
            let tx = tx.clone();
            tasks.spawn(async move {
                while let Ok((stream, from)) = listener.accept().await {
                    let inner = Arc::clone(&inner);
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        if let Some(admitted) = admit_push(&inner, stream, from).await {
                            let _ = tx.send(admitted).await;
                        }
                    });
                }
            });
        }
        Ok(PushListener { rx, _tasks: tasks })
    }
}

impl Inner {
    fn register(&self, id: DeviceId, role: PeerRole, live: Live) {
        if let Live::Link(link) = &live
            && let Some(shared) = link.upgrade()
        {
            shared.set_kind(self.roster.borrow().paths.get(&id).cloned());
        }
        let mut all = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(_, _, l)| match l {
            Live::Link(w) => w.upgrade().is_some_and(|s| !s.ended()),
            Live::Push(w) => w.strong_count() > 0,
        });
        all.push((id, role, live));
    }

    /// Takes in a new `status`: the roster, the paths, and the end of
    /// everything whose peer lost its place.
    fn refresh(&self, status: &Status) {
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
            match l {
                Live::Link(w) => {
                    let Some(shared) = w.upgrade() else {
                        return false;
                    };
                    if !keep {
                        shared.close(CloseReason::Removed);
                        return false;
                    }
                    shared.set_kind(roster.paths.get(id).cloned());
                    !shared.ended()
                }
                Live::Push(w) => {
                    let Some(kill) = w.upgrade() else {
                        return false;
                    };
                    if !keep {
                        kill.send_replace(true);
                    }
                    keep
                }
            }
        });
        drop(live);
        self.roster.send_if_modified(|current| {
            let changed = *current != roster;
            *current = roster;
            changed
        });
    }
}

async fn watch_tailnet(inner: Weak<Inner>) {
    loop {
        let bus = match inner.upgrade() {
            Some(inner) => inner.api.watch().await,
            None => return,
        };
        let Ok(mut bus) = bus else {
            tokio::time::sleep(RETRY).await;
            continue;
        };
        loop {
            let changed = tokio::time::timeout(POLL, bus.changed()).await;
            if matches!(changed, Ok(Err(_))) {
                break;
            }
            let Some(inner) = inner.upgrade() else {
                return;
            };
            if let Ok(status) = inner.api.status().await {
                inner.refresh(&status);
            }
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// A group being bound.
struct Pending {
    peer: Peer,
    conns: [Option<TcpStream>; 4],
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
        wire::exchange(&mut stream, &core_schema::SCHEMA_HASH)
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
    match bind {
        ChannelBind::Primary => open_group(&inner, peer, stream, &pending).await,
        ChannelBind::Secondary {
            conn_epoch,
            channel,
        } => {
            let group = join_group(peer, stream, conn_epoch, channel, &pending).await;
            if let Some(group) = group {
                let [Some(c0), Some(c1), Some(c2), Some(c3)] = group.conns else {
                    return;
                };
                let link = TcpLink::start(group.peer.id, conn_epoch, [c0, c1, c2, c3], config);
                inner.register(
                    group.peer.id,
                    group.peer.role,
                    Live::Link(Arc::downgrade(link.shared())),
                );
                let _ = links.send((link, group.peer)).await;
            }
        }
    }
}

/// A Primary opens a group under a new epoch; one still incomplete when
/// the group timeout runs out is closed whole.
async fn open_group(inner: &Inner, peer: Peer, mut stream: TcpStream, pending: &Groups) {
    let epoch = ConnEpoch(inner.epochs.fetch_add(1, Ordering::Relaxed) + 1);
    let ready = PrimaryReady {
        conn_epoch: epoch,
        acceptor: inner.me.id,
    };
    if stream.set_nodelay(true).is_err()
        || wire::write_frame(&mut stream, &codec::encode(&ready))
            .await
            .is_err()
    {
        return;
    }
    pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            epoch,
            Pending {
                peer,
                conns: [Some(stream), None, None, None],
            },
        );
    tokio::time::sleep(inner.link.group_timeout).await;
    let late = pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&epoch);
    for mut conn in late.into_iter().flat_map(|p| p.conns).flatten() {
        let _ = wire::write_close(&mut conn, CloseReason::Protocol).await;
    }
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
            Some(group) if fits && group.peer.id == peer.id && group.conns[slot].is_none() => {
                group.conns[slot] = Some(stream);
                if group.conns.iter().all(Option::is_some) {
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

async fn admit_push(
    inner: &Arc<Inner>,
    mut stream: TcpStream,
    from: SocketAddr,
) -> Option<(Peer, PushStream)> {
    let hello = tokio::time::timeout(
        inner.link.connect_timeout,
        wire::exchange(&mut stream, &core_schema::push::PUSH_SCHEMA_HASH),
    )
    .await;
    if !matches!(hello, Ok(Ok(()))) {
        return None;
    }
    let peer = match inner.api.whois(from).await {
        Ok(Some(node)) => inner
            .config
            .peer_of_whois(&node.node)
            .filter(|p| p.role == PeerRole::Host),
        _ => None,
    };
    let Some(peer) = peer else {
        let _ = wire::write_close(&mut stream, CloseReason::Unauthorized).await;
        return None;
    };
    stream.set_nodelay(true).ok()?;
    let (push, kill) = PushStream::new(stream);
    inner.register(peer.id, peer.role, Live::Push(Arc::downgrade(&kill)));
    Some((peer, push))
}

/// Links as peers complete them.
#[derive(Debug)]
pub struct Listener {
    rx: mpsc::Receiver<(TcpLink, Peer)>,
    _tasks: JoinSet<()>,
}

impl Listener {
    /// The next complete link and who is on the other end.
    ///
    /// # Errors
    /// [`PortError::Closed`] once the listener stopped.
    pub async fn accept(&mut self) -> PortResult<(TcpLink, Peer)> {
        self.rx.recv().await.ok_or(PortError::Closed)
    }
}

/// Hosts' push connections as they arrive.
#[derive(Debug)]
pub struct PushListener {
    rx: mpsc::Receiver<(Peer, PushStream)>,
    _tasks: JoinSet<()>,
}

impl PushListener {
    /// # Errors
    /// [`PortError::Closed`] once the listener stopped.
    pub async fn accept(&mut self) -> PortResult<(Peer, PushStream)> {
        self.rx.recv().await.ok_or(PortError::Closed)
    }
}
