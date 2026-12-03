//! The host on the Tailnet (design §4, §7): its node, the links of its
//! peers and the roster. It runs beside the daemon, so the host's local
//! duties never wait for it.
//!
//! The host is who the Tailnet says it is: its node's stable ID is its
//! [`DeviceId`], kept in `<root>/host` the first time so the daemon can
//! start before tailscaled is up. A later start on a node with another ID
//! stays off the network: the sessions of the data directory name the old
//! one.

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use core_schema::control::{KnownPeer, PeerRole};
use core_schema::ids::DeviceId;
use net_tailscale::{COCKPIT_PORT, LinkConfig, Peer, Tailnet, TailnetConfig};
use tokio::sync::mpsc;

use crate::daemon::{Dialing, Handle, Net, Report};
use crate::push::Pusher;

/// Who may link to a host.
const ACCEPT: [PeerRole; 2] = [PeerRole::Client, PeerRole::Host];

/// The file that keeps the host's ID.
const HOST_FILE: &str = "host";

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

/// The host's ID as `<root>/host` keeps it, if it was ever on the Tailnet.
///
/// # Errors
/// The file cannot be read or holds no valid ID.
pub fn kept_host(root: &Path) -> Result<Option<DeviceId>, String> {
    let path = root.join(HOST_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => DeviceId::new(text.trim())
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Keeps the host's ID in `<root>/host`, replacing the file whole.
///
/// # Errors
/// The file cannot be written.
pub fn keep_host(root: &Path, host: DeviceId) -> Result<(), String> {
    let path = root.join(HOST_FILE);
    let temp = root.join(format!("{HOST_FILE}.new"));
    let written = std::fs::create_dir_all(root)
        .and_then(|()| std::fs::File::create(&temp))
        .and_then(|mut file| {
            writeln!(file, "{host}")?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, &path));
    written.map_err(|e| format!("{}: {e}", path.display()))
}

/// Starts the host's node, waiting for tailscaled to run.
///
/// # Errors
/// The configuration has no `[tailnet]`, or this device is not a host of
/// the Tailnet.
pub async fn join(config: Option<TailnetConfig>) -> Result<Tailnet, String> {
    let config = config.ok_or("cockpit.toml has no [tailnet]: the host cannot join the network")?;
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
            let ip = {
                let roster = tailnet.roster();
                let roster = roster.borrow();
                let peer = roster
                    .peers
                    .get(&host)
                    .filter(|p| p.role == PeerRole::Host)
                    .ok_or("it is not a Cockpit host in the Tailnet")?;
                *peer
                    .addrs
                    .iter()
                    .find(|ip| ip.is_ipv4())
                    .or_else(|| peer.addrs.first())
                    .ok_or("it has no address")?
            };
            let (link, peer) = tailnet
                .dial(SocketAddr::new(ip, COCKPIT_PORT))
                .await
                .map_err(|e| e.to_string())?;
            if peer.id != host {
                return Err(format!("{ip} is {} now", peer.id));
            }
            peers.serve(link, known(&peer));
            Ok(())
        })
    }
}

/// Serves the host's peers on its node until the node stops: the roster
/// goes to the daemon on every change, and every link a peer completes
/// is served by it.
///
/// # Errors
/// The node is not the host the data directory belongs to, or it cannot
/// listen.
pub async fn run(
    tailnet: Tailnet,
    host: DeviceId,
    peers: Handle,
    pusher: Pusher,
    reports: mpsc::UnboundedSender<Report>,
) -> Result<(), String> {
    let me = tailnet.me().clone();
    if me.id != host {
        return Err(format!(
            "this device is {} on the Tailnet, but its data belong to host {host}; \
             move them aside or run cockpit reset-store",
            me.id
        ));
    }
    let tailnet = Arc::new(tailnet);
    let mut listener = tailnet
        .listen(COCKPIT_PORT, &ACCEPT)
        .await
        .map_err(|e| format!("listening on port {COCKPIT_PORT}: {e}"))?;
    pusher.joined(&tailnet);
    peers.joined(
        me.label.clone(),
        Arc::new(HostNet {
            tailnet: tailnet.clone(),
            peers: peers.clone(),
        }),
    );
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
    let _ = reports.send(Report::Online(
        me.addrs
            .iter()
            .map(|ip| SocketAddr::new(*ip, COCKPIT_PORT))
            .collect(),
    ));
    while let Ok((link, peer)) = listener.accept().await {
        peers.serve(link, known(&peer));
    }
    watching.abort();
    Ok(())
}
