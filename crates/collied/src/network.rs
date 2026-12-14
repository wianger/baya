//! The host on the Tailnet (design §4, §7): its node, the links of its
//! peers and the roster. It runs beside the daemon, so the host's local
//! duties never wait for it.
//!
//! The host is who the Tailnet says it is: its node's stable ID is its
//! [`DeviceId`], kept in `<root>/host` the first time so the daemon can
//! start before tailscaled is up. A later start on a node with another ID
//! stays off the network: the sessions of the data directory name the old
//! one.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use core_ports::{CloseReason, Transport as _};
use core_schema::control::{KnownPeer, PeerRole};
use core_schema::ids::DeviceId;
use net_tailscale::{COLLIE_PORT, LinkConfig, Listener, Peer, Tailnet, TailnetConfig};
use tokio::sync::{mpsc, watch};

use crate::daemon::{Dialing, Handle, Net, Report};

/// Who may link to a host.
const ACCEPT: [PeerRole; 2] = [PeerRole::Client, PeerRole::Host];

/// How long the host waits to listen again after its port would not
/// bind, doubling up to [`LISTEN_PAUSE_MAX`].
const LISTEN_PAUSE_FIRST: Duration = Duration::from_secs(1);
const LISTEN_PAUSE_MAX: Duration = Duration::from_secs(60);

/// The peer as the daemon knows it.
#[must_use]
pub fn known(peer: &Peer) -> KnownPeer {
    KnownPeer {
        id: peer.id,
        label: peer.label.clone(),
        addrs: peer.addrs.iter().map(ToString::to_string).collect(),
        role: peer.role,
    }
}

/// Starts the host's node, waiting for tailscaled to run.
///
/// # Errors
/// The configuration has no `[tailnet]`, or this device is not a host of
/// the Tailnet.
pub async fn join(config: Option<collie_config::Tailnet>) -> Result<Tailnet, String> {
    let config = config.ok_or("collie.toml has no [tailnet]: the host cannot join the network")?;
    let config = TailnetConfig {
        users: config.users,
        host_tag: config.host_tag,
        localapi: config
            .localapi
            .unwrap_or_else(net_tailscale::default_endpoint),
    };
    Tailnet::start(config, PeerRole::Host, LinkConfig::default())
        .await
        .map_err(|e| e.to_string())
}

/// Dials other hosts at the address the roster gives them.
struct HostNet {
    tailnet: Arc<Tailnet>,
    peers: Handle,
}

impl Net for HostNet {
    fn dial(&self, host: DeviceId) -> Dialing {
        let (tailnet, peers) = (self.tailnet.clone(), self.peers.clone());
        Box::pin(async move {
            // Every address it has, IPv4 first: one IPv6 address this host
            // cannot route keeps it from no peer.
            let mut ips = {
                let roster = tailnet.roster();
                let roster = roster.borrow();
                let peer = roster
                    .peers
                    .get(&host)
                    .filter(|p| p.role == PeerRole::Host)
                    .ok_or("it is not a Collie host in the Tailnet")?;
                peer.addrs.clone()
            };
            ips.sort_by_key(|ip| !ip.is_ipv4());
            let mut why = "it has no address".to_owned();
            let mut dialed = None;
            for ip in ips {
                match tailnet.dial(SocketAddr::new(ip, COLLIE_PORT)).await {
                    Ok((link, peer)) if peer.id == host => {
                        dialed = Some((link, peer));
                        break;
                    }
                    Ok((link, peer)) => {
                        link.close(CloseReason::Normal);
                        why = format!("{ip} is {} now", peer.id);
                    }
                    Err(e) => why = e.to_string(),
                }
            }
            let (link, peer) = dialed.ok_or(why)?;
            peers.serve(link, known(&peer));
            Ok(())
        })
    }
}

/// Serves the host's peers on its node until the node stops: the roster
/// goes to the daemon on every change, and every link a peer completes
/// is served by it.
///
/// A port that will not bind (another program holds it for a moment) is
/// tried again, and said each time, until it does: a host never stays off
/// the network for a passing reason.
///
/// # Errors
/// The node is not the host the data directory belongs to.
pub async fn run(
    tailnet: Tailnet,
    host: DeviceId,
    peers: Handle,
    reports: mpsc::UnboundedSender<Report>,
) -> Result<(), String> {
    let me = tailnet.me();
    if me.id != host {
        return Err(format!(
            "this device is {} on the Tailnet, but its data belong to host {host}: \
             sign this device in as {host} again, or move the data directory aside \
             to start it as a new host",
            me.id
        ));
    }
    let tailnet = Arc::new(tailnet);
    let mut listener = listen(&tailnet, &reports).await;
    let net: Arc<dyn Net> = Arc::new(HostNet {
        tailnet: tailnet.clone(),
        peers: peers.clone(),
    });
    // Its name and where it listens, now and as they change.
    let named = tokio::spawn(follow_me(
        tailnet.me_changes(),
        listener.bound(),
        peers.clone(),
        net,
        reports.clone(),
    ));
    let mut roster = tailnet.roster();
    let watcher = peers.clone();
    let watching = tokio::spawn(async move {
        loop {
            let now = roster.borrow_and_update().clone();
            watcher.roster(now.peers.values().map(known).collect(), now.paths);
            if roster.changed().await.is_err() {
                return;
            }
        }
    });
    while let Ok((link, peer)) = listener.accept().await {
        peers.serve(link, known(&peer));
    }
    watching.abort();
    named.abort();
    Ok(())
}

/// Tells the daemon this host's name, and reports where it is online, at
/// once and on every change.
async fn follow_me(
    mut me: watch::Receiver<Peer>,
    mut bound: watch::Receiver<Vec<SocketAddr>>,
    peers: Handle,
    net: Arc<dyn Net>,
    reports: mpsc::UnboundedSender<Report>,
) {
    let mut label = None;
    loop {
        let name = me.borrow_and_update().label.clone();
        if label.as_ref() != Some(&name) {
            peers.joined(name.clone(), net.clone());
            label = Some(name.clone());
        }
        let addrs = bound.borrow_and_update().clone();
        let _ = reports.send(Report::Online { name, addrs });
        tokio::select! {
            changed = me.changed() => if changed.is_err() { return },
            changed = bound.changed() => if changed.is_err() { return },
        }
    }
}

/// Listens on the host's port, trying again after a pause that doubles
/// for as long as it will not bind.
async fn listen(tailnet: &Tailnet, reports: &mpsc::UnboundedSender<Report>) -> Listener {
    let mut pause = LISTEN_PAUSE_FIRST;
    loop {
        match tailnet.listen(COLLIE_PORT, &ACCEPT).await {
            Ok(listener) => return listener,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                let _ = reports.send(Report::PortTaken(COLLIE_PORT));
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(LISTEN_PAUSE_MAX);
            }
            Err(e) => {
                let _ = reports.send(Report::Warning(format!(
                    "cannot listen on port {COLLIE_PORT}: {e}; trying again in {} s",
                    pause.as_secs()
                )));
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(LISTEN_PAUSE_MAX);
            }
        }
    }
}
