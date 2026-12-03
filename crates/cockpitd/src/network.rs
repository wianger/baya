//! The host on the network (design §4, §7): enrollment, the host's node,
//! incoming peers. It runs beside the daemon, so the host's local duties
//! never wait for it.
//!
//! A host that is not enrolled yet shows a ticket ([`Report::Enroll`])
//! and waits for an Admin to use it. The enrollment is persisted before
//! the Admin hears it was accepted, so a host that dies in between comes
//! back enrolled. From then on every start binds the node from
//! `host_trust.db`, and every peer that passes the handshake is served by
//! the daemon.

use std::sync::Arc;

use core_schema::frozen::cert::{AdminCert, DeviceCert};
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{BuildVersion, Chain};
use net_iroh::{EnrollListener, Incoming, Node, NodeConfig, PeerRole, TrustRing, ticket_to_text};
use store_sqlite::{HostTrust, Ring, StoreRoot};
use tokio::sync::mpsc;

use crate::daemon::{Dialing, Gate, Handle, Report, random};
use crate::push::Pusher;
use core_schema::frozen::cert::AdminCert as Issuer;
use net_iroh::{Network, PeerAddr, TrustError};

/// Who may connect to a host.
const ACCEPT: [PeerRole; 3] = [PeerRole::Admin, PeerRole::Client, PeerRole::Host];

/// Where the host's trust decisions take effect: its node, which closes
/// the connections a CRL revokes, and the push relay, which learns of
/// every new entry. Other hosts are dialed through the node too.
struct HostGate {
    node: Arc<Node>,
    pusher: Pusher,
    peers: Handle,
}

impl Gate for HostGate {
    fn merge_crl(&self, crl: &Crl, issuers: &[Issuer]) -> Result<usize, TrustError> {
        let new = self.node.merge_crl(crl, issuers)?.new;
        if new > 0 {
            let (pusher, ring) = (self.pusher.clone(), self.node.trust());
            tokio::spawn(async move { pusher.crl_changed(&ring).await });
        }
        Ok(new)
    }

    fn trust(&self) -> TrustRing {
        self.node.trust()
    }

    fn dial(&self, addr: PeerAddr) -> Dialing {
        let (node, peers) = (self.node.clone(), self.peers.clone());
        Box::pin(async move {
            let transport = node
                .connect(&addr, &[PeerRole::Host])
                .await
                .map_err(|e| e.to_string())?;
            let peer = transport.peer().clone();
            peers.serve(transport, peer, true);
            Ok(())
        })
    }
}

/// The version this build announces in its Hello.
fn build_version() -> BuildVersion {
    BuildVersion::new(env!("CARGO_PKG_VERSION")).expect("crate versions are printable")
}

/// The name a ticket suggests for this host.
fn machine_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "host".to_owned())
}

/// Joins the network and serves peers until the node closes.
///
/// # Errors
/// The store cannot be read or written, or the node cannot be bound.
pub async fn run(
    root: StoreRoot,
    network: Network,
    label: Option<String>,
    peers: Handle,
    pusher: Pusher,
    reports: mpsc::UnboundedSender<Report>,
) -> Result<(), String> {
    let mut trust = HostTrust::open(&root, random).map_err(|e| e.to_string())?;
    let secret = trust.secret_key().map_err(|e| e.to_string())?;
    let label = label.unwrap_or_else(machine_name);
    let node = match trust.ring().map_err(|e| e.to_string())? {
        Some(ring) => {
            let (ring, chain) = ring_from(&trust, &ring)?;
            bind(ring, chain, secret, &network).await?
        }
        None => enroll(&mut trust, secret, label, &network, &reports).await?,
    };
    let node = Arc::new(node);
    peers.joined(Arc::new(HostGate {
        node: node.clone(),
        pusher: pusher.clone(),
        peers: peers.clone(),
    }));
    pusher.joined(&node).await;
    node.online().await;
    let addr = node.addr();
    peers.online(addr.relays.clone(), addr.direct.clone());
    let _ = reports.send(Report::Online {
        relays: addr.relays,
        direct: addr.direct,
    });
    while let Some(incoming) = node.accept().await {
        match incoming {
            Incoming::Connected(transport) => {
                let peer = transport.peer().clone();
                peers.serve(transport, peer, false);
            }
            Incoming::Rejected { remote, error } => {
                let who =
                    remote.map_or_else(|| "a peer".to_owned(), |d| core_schema::hex::hex(&d.0));
                let _ = reports.send(Report::Warning(format!("{who} was refused: {error}")));
            }
        }
    }
    Ok(())
}

/// The ring as `host_trust.db` keeps it.
fn ring_from(trust: &HostTrust, ring: &Ring) -> Result<(TrustRing, Chain), String> {
    let mut ring_now = TrustRing::new(ring.root_key).map_err(|e| e.to_string())?;
    let admins = trust
        .admins()
        .map_err(|e| e.to_string())?
        .iter()
        .map(|bytes| AdminCert::decode(bytes))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("a kept AdminCert: {e}"))?;
    let crl = match trust.crl().map_err(|e| e.to_string())? {
        Some(bytes) => Crl::decode(&bytes).map_err(|e| format!("the kept CRL: {e}"))?,
        None => Crl::default(),
    };
    ring_now
        .merge(&crl, &admins)
        .map_err(|e| format!("the kept CRL: {e}"))?;
    let admin =
        AdminCert::decode(&ring.admin_cert).map_err(|e| format!("the kept AdminCert: {e}"))?;
    let host =
        DeviceCert::decode(&ring.host_cert).map_err(|e| format!("the kept DeviceCert: {e}"))?;
    Ok((ring_now, Chain::Device(admin, host)))
}

async fn bind(
    ring: TrustRing,
    chain: Chain,
    secret: [u8; 32],
    network: &Network,
) -> Result<Node, String> {
    Node::bind(
        NodeConfig {
            secret_key: secret,
            chain,
            build_version: build_version(),
            accept: ACCEPT.to_vec(),
            network: network.clone(),
        },
        ring,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Shows a ticket and waits for an Admin to use it.
async fn enroll(
    trust: &mut HostTrust,
    secret: [u8; 32],
    label: String,
    network: &Network,
    reports: &mpsc::UnboundedSender<Report>,
) -> Result<Node, String> {
    let mut listener = EnrollListener::bind(secret, random(), label, build_version(), network)
        .await
        .map_err(|e| e.to_string())?;
    let ticket = listener.ticket().await;
    let _ = reports.send(Report::Enroll(ticket_to_text(&ticket)));
    loop {
        let enrolled = match listener.next().await {
            Ok(enrolled) => enrolled,
            Err(net_iroh::EnrollError::Closed) => {
                return Err("the enrollment endpoint closed".to_owned());
            }
            Err(e) => {
                let _ = reports.send(Report::Warning(format!("an enrollment failed: {e}")));
                continue;
            }
        };
        let Chain::Device(admin, host) = &enrolled.chain else {
            unreachable!("an enrolled host's chain ends in its DeviceCert")
        };
        let ring = Ring {
            root_key: enrolled.ring.root(),
            host_cert: host.encode(),
            admin_cert: admin.encode(),
        };
        let admins: Vec<([u8; 16], Vec<u8>)> = enrolled
            .ring
            .admins()
            .map(|a| (a.cert_id.0, a.encode()))
            .collect();
        trust
            .enroll(&ring, &admins, &enrolled.ring.crl().encode())
            .map_err(|e| e.to_string())?;
        return listener
            .into_node(enrolled, ACCEPT.to_vec())
            .await
            .map_err(|e| e.to_string());
    }
}
