//! One device's iroh endpoint: dialing, accepting, and closing connections
//! whose certificates are revoked.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use core_ports::CloseReason;
use core_schema::frozen::cert::AdminCert;
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{BuildVersion, Chain, Hello};
use core_schema::ids::DeviceId;
use core_schema::net::ALPN;
use iroh::endpoint::{Connection, WeakConnectionHandle, presets};
use iroh::{
    Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr, Watcher as _,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::handshake::{self, HandshakeError, Local};
use crate::stream::code;
use crate::transport::IrohTransport;
use crate::trust::{Peer, PeerRole, TrustError, TrustRing};

/// The device ID (transport public key) of a secret key.
#[must_use]
pub fn device_id(secret_key: &[u8; 32]) -> DeviceId {
    DeviceId(*SecretKey::from_bytes(secret_key).public().as_bytes())
}

/// How a node reaches the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    /// Relays of our own (design §4: a private `iroh-relay`).
    pub relays: Vec<String>,
    /// Also use n0's public relays, as a fallback.
    pub public_relays: bool,
    /// Publish and resolve addresses through n0's DNS, so a peer is found
    /// by its key alone after its addresses change.
    pub address_lookup: bool,
    /// Local socket to bind; any port on all interfaces when `None`.
    pub bind: Option<SocketAddr>,
}

impl Network {
    /// Production: our relays plus n0's, with address lookup.
    #[must_use]
    pub fn internet(relays: Vec<String>) -> Self {
        Self {
            relays,
            public_relays: true,
            address_lookup: true,
            bind: None,
        }
    }

    pub(crate) fn has_relays(&self) -> bool {
        self.public_relays || !self.relays.is_empty()
    }

    /// Direct addresses only, on loopback: no relay, no lookup.
    #[must_use]
    pub fn loopback() -> Self {
        Self {
            relays: Vec::new(),
            public_relays: false,
            address_lookup: false,
            bind: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("the certificate chain's leaf key is not this node's key")]
    ChainKeyMismatch,
    #[error("invalid relay URL {url}: {reason}")]
    RelayUrl { url: String, reason: String },
    #[error("invalid address {0}")]
    Address(String),
    #[error("binding the endpoint failed: {0}")]
    Bind(String),
}

/// Where to reach a peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerAddr {
    pub id: DeviceId,
    pub relays: Vec<String>,
    pub direct: Vec<SocketAddr>,
}

impl PeerAddr {
    pub(crate) fn to_iroh(&self) -> Result<EndpointAddr, NodeError> {
        let id = iroh::EndpointId::from_bytes(&self.id.0)
            .map_err(|_| NodeError::Address(format!("{:?} is not a key", self.id)))?;
        let mut addrs = Vec::new();
        for url in &self.relays {
            addrs.push(TransportAddr::Relay(parse_relay(url)?));
        }
        addrs.extend(self.direct.iter().copied().map(TransportAddr::Ip));
        Ok(EndpointAddr::from_parts(id, addrs))
    }

    pub(crate) fn from_iroh(addr: &EndpointAddr) -> Self {
        Self {
            id: DeviceId(*addr.id.as_bytes()),
            relays: addr.relay_urls().map(ToString::to_string).collect(),
            direct: addr.ip_addrs().copied().collect(),
        }
    }
}

fn parse_relay(url: &str) -> Result<RelayUrl, NodeError> {
    url.parse()
        .map_err(|e: iroh::RelayUrlParseError| NodeError::RelayUrl {
            url: url.to_owned(),
            reason: e.to_string(),
        })
}

/// Waits until `endpoint` can be reached: through a home relay when it has
/// relays, else through a direct address.
pub(crate) async fn reachable(endpoint: &Endpoint, network: &Network) {
    if network.has_relays() {
        endpoint.online().await;
        return;
    }
    let mut watcher = endpoint.watch_addr();
    loop {
        if watcher.get().ip_addrs().next().is_some() {
            return;
        }
        if watcher.updated().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// Builds an endpoint for `network` serving `alpns`.
pub(crate) async fn endpoint(
    secret_key: [u8; 32],
    network: &Network,
    alpns: Vec<Vec<u8>>,
) -> Result<Endpoint, NodeError> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&secret_key))
        .alpns(alpns);
    let mut relays = Vec::new();
    for url in &network.relays {
        relays.push(parse_relay(url)?);
    }
    let map = RelayMap::from_iter(relays);
    if network.public_relays {
        map.extend(&RelayMode::Default.relay_map());
    }
    builder = builder.relay_mode(if map.is_empty() {
        RelayMode::Disabled
    } else {
        RelayMode::Custom(map)
    });
    if network.address_lookup {
        builder = builder
            .address_lookup(iroh::address_lookup::PkarrPublisher::n0_dns())
            .address_lookup(iroh::address_lookup::PkarrResolver::n0_dns())
            .address_lookup(iroh::address_lookup::DnsAddressLookup::n0_dns());
    }
    if let Some(addr) = network.bind {
        builder = builder
            .clear_ip_transports()
            .bind_addr(addr)
            .map_err(|e| NodeError::Bind(e.to_string()))?;
    }
    builder
        .bind()
        .await
        .map_err(|e| NodeError::Bind(e.to_string()))
}

/// What this node is and whom it lets in.
#[derive(Clone, Debug)]
pub struct NodeConfig {
    /// The transport key; its public half must be the chain's leaf key.
    pub secret_key: [u8; 32],
    pub chain: Chain,
    pub build_version: BuildVersion,
    /// Roles accepted on incoming connections; empty for a node that only
    /// dials.
    pub accept: Vec<PeerRole>,
    pub network: Network,
}

/// An incoming connection attempt.
#[derive(Debug)]
pub enum Incoming {
    Connected(IrohTransport),
    Rejected {
        remote: Option<DeviceId>,
        error: HandshakeError,
    },
}

/// Live connections by QUIC connection ID, kept weakly so the registry
/// never keeps a connection open.
type Registry = HashMap<usize, (Peer, WeakConnectionHandle)>;

#[derive(Debug)]
struct Shared {
    hello: Hello,
    ring: Mutex<TrustRing>,
    /// Lock order: `live`, then `ring`.
    live: Mutex<Registry>,
}

/// Registers a connection unless its peer was revoked while the handshake
/// ran, and forgets it once it closes.
fn register(shared: &Arc<Shared>, conn: &Connection, peer: &Peer) -> bool {
    let mut live = shared.live.lock().expect("registry lock");
    if !shared.ring.lock().expect("ring lock").still_trusted(peer) {
        conn.close(code(CloseReason::Revoked), b"");
        return false;
    }
    let id = conn.stable_id();
    let weak = conn.weak_handle();
    live.insert(id, (peer.clone(), weak.clone()));
    let shared = Arc::downgrade(shared);
    tokio::spawn(async move {
        weak.closed().await;
        if let Some(shared) = shared.upgrade() {
            shared.live.lock().expect("registry lock").remove(&id);
        }
    });
    true
}

/// What merging a CRL changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// Entries this node did not have.
    pub new: usize,
    /// Connected peers it revoked, now disconnected.
    pub revoked: Vec<Peer>,
}

/// A device's endpoint.
#[derive(Debug)]
pub struct Node {
    endpoint: Endpoint,
    network: Network,
    shared: Arc<Shared>,
    incoming: tokio::sync::Mutex<mpsc::Receiver<Incoming>>,
    acceptor: Option<JoinHandle<()>>,
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Some(acceptor) = &self.acceptor {
            acceptor.abort();
        }
    }
}

/// The chain must end in the key the node runs with.
fn check_leaf(chain: &Chain, key: [u8; 32]) -> Result<(), NodeError> {
    let leaf = match chain {
        Chain::Admin(admin) => admin.node_key,
        Chain::Device(_, device) => device.device_key,
    };
    if leaf == key {
        Ok(())
    } else {
        Err(NodeError::ChainKeyMismatch)
    }
}

/// Incoming connections not yet taken by [`Node::accept`].
const PENDING_CONNECTIONS: usize = 16;

impl Node {
    /// Binds the endpoint and, when `config.accept` is not empty, starts
    /// accepting. Must run inside a tokio runtime.
    ///
    /// # Errors
    /// The chain is not for this key, a relay URL is invalid, or binding
    /// fails.
    pub async fn bind(config: NodeConfig, ring: TrustRing) -> Result<Self, NodeError> {
        // Refuse before binding any socket.
        check_leaf(
            &config.chain,
            *SecretKey::from_bytes(&config.secret_key)
                .public()
                .as_bytes(),
        )?;
        let endpoint = endpoint(config.secret_key, &config.network, Vec::new()).await?;
        Self::start(
            endpoint,
            &config.chain,
            config.build_version,
            config.accept,
            config.network,
            ring,
        )
    }

    /// Runs a node on an endpoint already bound with the transport key:
    /// checks the chain against it, switches it to [`ALPN`] and starts
    /// accepting.
    pub(crate) fn start(
        endpoint: Endpoint,
        chain: &Chain,
        build_version: BuildVersion,
        accept: Vec<PeerRole>,
        network: Network,
        ring: TrustRing,
    ) -> Result<Self, NodeError> {
        check_leaf(chain, *endpoint.id().as_bytes())?;
        let accepting = !accept.is_empty();
        endpoint.set_alpns(if accepting {
            vec![ALPN.to_vec()]
        } else {
            Vec::new()
        });
        let shared = Arc::new(Shared {
            hello: Hello {
                schema_hash: core_schema::SCHEMA_HASH,
                build_version,
                certs: chain.to_slots(),
            },
            ring: Mutex::new(ring),
            live: Mutex::new(HashMap::new()),
        });
        let (tx, rx) = mpsc::channel(PENDING_CONNECTIONS);
        let acceptor = accepting
            .then(|| tokio::spawn(accept_loop(endpoint.clone(), shared.clone(), accept, tx)));
        Ok(Self {
            endpoint,
            network,
            shared,
            incoming: tokio::sync::Mutex::new(rx),
            acceptor,
        })
    }

    #[must_use]
    pub fn id(&self) -> DeviceId {
        DeviceId(*self.endpoint.id().as_bytes())
    }

    /// The addresses this node is reachable at right now.
    #[must_use]
    pub fn addr(&self) -> PeerAddr {
        PeerAddr::from_iroh(&self.endpoint.addr())
    }

    /// Waits until the node has a home relay or, without relays, a direct
    /// address.
    pub async fn online(&self) {
        reachable(&self.endpoint, &self.network).await;
    }

    pub(crate) fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub(crate) fn hello(&self) -> &Hello {
        &self.shared.hello
    }

    /// Tells the endpoint the network changed (Android connectivity
    /// callbacks), so it re-probes paths at once instead of on a timer.
    pub async fn network_changed(&self) {
        self.endpoint.network_change().await;
    }

    /// Dials `addr` and runs the handshake, accepting only `allowed` roles.
    ///
    /// # Errors
    /// The connection fails, the versions differ, either side rejects the
    /// other's certificates, or the peer was revoked meanwhile.
    pub async fn connect(
        &self,
        addr: &PeerAddr,
        allowed: &[PeerRole],
    ) -> Result<IrohTransport, HandshakeError> {
        let target = addr
            .to_iroh()
            .map_err(|e| HandshakeError::Connection(e.to_string()))?;
        let conn = self
            .endpoint
            .connect(target, ALPN)
            .await
            .map_err(|e| HandshakeError::Connection(e.to_string()))?;
        let local = Local {
            hello: &self.shared.hello,
            ring: &self.shared.ring,
            allowed,
        };
        let peer = handshake::dial(&conn, &local).await?;
        if !register(&self.shared, &conn, &peer) {
            return Err(HandshakeError::Untrusted(TrustError::RevokedMeanwhile));
        }
        Ok(IrohTransport::new(conn, peer))
    }

    /// The next incoming connection attempt; `None` once the node is
    /// closed or does not accept.
    pub async fn accept(&self) -> Option<Incoming> {
        self.incoming.lock().await.recv().await
    }

    /// Merges a received CRL and at once closes, with
    /// [`CloseReason::Revoked`], every connection whose chain it revokes.
    /// When entries were new, the caller persists [`trust`](Self::trust)
    /// and passes the list on.
    ///
    /// # Errors
    /// The list does not verify; nothing changed.
    ///
    /// # Panics
    /// If a lock is poisoned.
    pub fn merge_crl(&self, crl: &Crl, issuers: &[AdminCert]) -> Result<Merged, TrustError> {
        let mut live = self.shared.live.lock().expect("registry lock");
        let mut ring = self.shared.ring.lock().expect("ring lock");
        let new = ring.merge(crl, issuers)?;
        let mut kicked = Vec::new();
        live.retain(|_, (peer, weak)| {
            if ring.still_trusted(peer) {
                return true;
            }
            if let Some(conn) = weak.upgrade() {
                conn.close(code(CloseReason::Revoked), b"");
            }
            kicked.push(peer.clone());
            false
        });
        Ok(Merged {
            new,
            revoked: kicked,
        })
    }

    /// A copy of the current trust state, for persisting.
    ///
    /// # Panics
    /// If a lock is poisoned.
    #[must_use]
    pub fn trust(&self) -> TrustRing {
        self.shared.ring.lock().expect("ring lock").clone()
    }

    /// Closes every connection and the endpoint.
    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

async fn accept_loop(
    endpoint: Endpoint,
    shared: Arc<Shared>,
    allowed: Vec<PeerRole>,
    tx: mpsc::Sender<Incoming>,
) {
    let allowed: Arc<[PeerRole]> = allowed.into();
    while let Some(incoming) = endpoint.accept().await {
        let shared = shared.clone();
        let allowed = allowed.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let outcome = match incoming.accept() {
                Ok(accepting) => match accepting.await {
                    Ok(conn) => answer(&shared, &allowed, conn).await,
                    Err(e) => Incoming::Rejected {
                        remote: None,
                        error: HandshakeError::Connection(e.to_string()),
                    },
                },
                Err(e) => Incoming::Rejected {
                    remote: None,
                    error: HandshakeError::Connection(e.to_string()),
                },
            };
            let _ = tx.send(outcome).await;
        });
    }
}

async fn answer(shared: &Arc<Shared>, allowed: &[PeerRole], conn: Connection) -> Incoming {
    let remote = Some(DeviceId(*conn.remote_id().as_bytes()));
    let local = Local {
        hello: &shared.hello,
        ring: &shared.ring,
        allowed,
    };
    match handshake::answer(&conn, &local).await {
        Ok(peer) if register(shared, &conn, &peer) => {
            Incoming::Connected(IrohTransport::new(conn, peer))
        }
        Ok(_) => Incoming::Rejected {
            remote,
            error: HandshakeError::Untrusted(TrustError::RevokedMeanwhile),
        },
        Err(error) => Incoming::Rejected { remote, error },
    }
}
