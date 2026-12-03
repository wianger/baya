#![allow(dead_code, reason = "each test binary uses part of the fixture")]

use std::time::Duration;

use core_ports::Rng as _;
use core_schema::frozen::cert::{AdminCert, DeviceCert, DeviceRole, Label};
use core_schema::frozen::hello::{BuildVersion, Chain};
use core_schema::ids::{CertId, DeviceId, UnixMillis};
use iroh::endpoint::{Connection, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr};
use net_iroh::{
    Incoming, IrohTransport, Network, Node, NodeConfig, PeerAddr, PeerRole, RootKey, TrustRing,
    issue_device, new_cert_id,
};
use testkit::{SeqRng, SoftSigner};

pub(crate) const NOW: UnixMillis = UnixMillis(1_764_720_000_000);
/// Generous bound for anything that should be quick on loopback.
pub(crate) const QUICK: Duration = Duration::from_secs(5);

pub(crate) fn secret(n: u8) -> [u8; 32] {
    [n; 32]
}

pub(crate) fn public(secret: [u8; 32]) -> [u8; 32] {
    *SecretKey::from_bytes(&secret).public().as_bytes()
}

pub(crate) fn version() -> BuildVersion {
    BuildVersion::new("0.1.0+test").unwrap()
}

/// A Trust Ring: one Root, Admins signing through software "hardware".
pub(crate) struct Ring {
    pub(crate) rng: SeqRng,
    pub(crate) root: RootKey,
}

/// An Admin: its certificate, hardware signer and transport secret.
pub(crate) struct Admin {
    pub(crate) cert: AdminCert,
    pub(crate) signer: SoftSigner,
    pub(crate) secret: [u8; 32],
}

impl Ring {
    pub(crate) fn new(seed: u64) -> Self {
        let rng = SeqRng::new(seed);
        let root = RootKey::generate(&rng);
        Self { rng, root }
    }

    pub(crate) fn trust(&self) -> TrustRing {
        TrustRing::new(self.root.public()).unwrap()
    }

    pub(crate) fn admin(&self, secret: [u8; 32], label: &str) -> Admin {
        let mut seed = [0; 32];
        self.rng.fill(&mut seed);
        let signer = SoftSigner::from_seed(seed);
        let cert = self.root.issue_admin(
            new_cert_id(&self.rng),
            NOW,
            public(secret),
            core_ports::HardwareSigner::public_key(&signer),
            Label::new(label).unwrap(),
        );
        Admin {
            cert,
            signer,
            secret,
        }
    }

    pub(crate) async fn device(
        &self,
        admin: &Admin,
        role: DeviceRole,
        secret: [u8; 32],
        label: &str,
    ) -> DeviceCert {
        issue_device(
            &admin.signer,
            &admin.cert,
            new_cert_id(&self.rng),
            role,
            NOW,
            public(secret),
            Label::new(label).unwrap(),
        )
        .await
        .unwrap()
    }

    pub(crate) fn cert_id(&self) -> CertId {
        new_cert_id(&self.rng)
    }
}

pub(crate) fn config(secret: [u8; 32], chain: Chain, accept: &[PeerRole]) -> NodeConfig {
    NodeConfig {
        secret_key: secret,
        chain,
        build_version: version(),
        accept: accept.to_vec(),
        network: Network::loopback(),
    }
}

pub(crate) async fn node(
    secret: [u8; 32],
    chain: Chain,
    accept: &[PeerRole],
    trust: TrustRing,
) -> Node {
    Node::bind(config(secret, chain, accept), trust)
        .await
        .unwrap()
}

/// The next incoming attempt, which must arrive quickly.
pub(crate) async fn incoming(node: &Node) -> Incoming {
    tokio::time::timeout(QUICK, node.accept())
        .await
        .expect("an incoming attempt")
        .expect("node accepts")
}

pub(crate) async fn connected(node: &Node) -> IrohTransport {
    match incoming(node).await {
        Incoming::Connected(t) => t,
        Incoming::Rejected { error, .. } => panic!("rejected: {error}"),
    }
}

/// A bare iroh endpoint on loopback, for speaking the protocol wrongly.
pub(crate) async fn raw_endpoint(secret: [u8; 32], alpns: Vec<Vec<u8>>) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&secret))
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .alpns(alpns)
        .bind()
        .await
        .unwrap()
}

pub(crate) fn iroh_addr(addr: &PeerAddr) -> EndpointAddr {
    EndpointAddr::from_parts(
        iroh::EndpointId::from_bytes(&addr.id.0).unwrap(),
        addr.direct.iter().copied().map(TransportAddr::Ip),
    )
}

pub(crate) fn raw_addr(endpoint: &Endpoint) -> PeerAddr {
    let addr = endpoint.addr();
    PeerAddr {
        id: DeviceId(*addr.id.as_bytes()),
        relays: Vec::new(),
        direct: addr.ip_addrs().copied().collect(),
    }
}

/// Dials `node` from a raw endpoint on the Cockpit ALPN.
pub(crate) async fn raw_dial(raw: &Endpoint, node: &Node) -> Connection {
    raw.connect(iroh_addr(&node.addr()), core_schema::net::ALPN)
        .await
        .unwrap()
}

/// The reason a peer closed a raw connection with.
pub(crate) fn close_reason(
    error: &iroh::endpoint::ConnectionError,
) -> Option<core_ports::CloseReason> {
    match error {
        iroh::endpoint::ConnectionError::ApplicationClosed(close) => {
            core_ports::CloseReason::from_code(close.error_code.into_inner())
        }
        _ => None,
    }
}

/// `dialer` dials `host` expecting a host; returns both sides' outcomes.
pub(crate) async fn link(
    dialer: &Node,
    host: &Node,
) -> (Result<IrohTransport, net_iroh::HandshakeError>, Incoming) {
    let addr = host.addr();
    tokio::join!(dialer.connect(&addr, &[PeerRole::Host]), incoming(host))
}

/// As [`link`], for a connection the host must accept.
pub(crate) async fn link_ok(
    dialer: &Node,
    host: &Node,
) -> (
    Result<IrohTransport, net_iroh::HandshakeError>,
    IrohTransport,
) {
    let addr = host.addr();
    tokio::join!(dialer.connect(&addr, &[PeerRole::Host]), connected(host))
}
