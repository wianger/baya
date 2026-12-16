//! This host among the others (design §4, §6): the devices of the
//! Tailnet, calls to other hosts, and the probes of edge-chasing deadlock
//! detection.
//!
//! - The network node reports every device in a Collie role: the roster.
//!   Every peer hears of the hosts in it ([`Notice::Welcome`]) first
//!   thing and on every change.
//! - Hosts tell each other their repository aliases, so a spawn naming a
//!   repository another host does not have is refused here.
//! - A call to a host goes over a link with it, either one it opened or one
//!   this host dials. Calls wait while the dial runs; the link's loss, or a
//!   failed dial, refuses them.
//! - A probe follows the waits from a session of this host; where they
//!   lead to another host, it is passed on there, each time with one hop
//!   less and a deadline of 2 s for every hop it may still go. A branch
//!   that runs out of hops or time is no cycle: never a false deadlock.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use core_ports::WorkerIpc;
use core_schema::collab::SessionRef;
use core_schema::control::{
    Control, KnownPeer, Notice, PathKind, PeerRole, PeerWelcome, Probe, Probed, Reply, Request,
};
use core_schema::control::{Refusal, Refused};
use core_schema::ids::DeviceId;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use super::{Daemon, Msg};
use crate::arbiter::{Chase, Waits};

/// How long one hop of a probe may take.
pub const PROBE_HOP: Duration = Duration::from_secs(2);

/// How this host reaches other hosts.
pub trait Net: Send + Sync {
    /// Links to `host` and hands the link to the daemon, which hears of it
    /// as of any peer.
    ///
    /// # Errors
    /// Why the host could not be reached.
    fn dial(&self, host: DeviceId) -> Dialing;
}

/// A dial under way.
pub type Dialing = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// Whether `name` is an absolute path on some host, Unix or Windows.
fn absolute_anywhere(name: &str) -> bool {
    let bytes = name.as_bytes();
    name.starts_with('/')
        || name.starts_with(r"\\")
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    // ------------------------------------------------------------ roster

    /// What every peer is told first: this host and the other hosts of the
    /// Tailnet.
    pub(super) fn welcome(&self, you: DeviceId) -> Control {
        Control::Notice(Notice::Welcome(PeerWelcome {
            device_id: self.host,
            you,
            label: self.label.clone().unwrap_or_else(|| self.host.to_string()),
            hosts: hosts_in(&self.roster),
            desktop: self.screen.is_some(),
        }))
    }

    /// The host is on the network as `label`, dialing through `net`;
    /// renamed, every peer hears the new name as it heard the old one.
    pub(super) fn joined(&mut self, label: String, net: std::sync::Arc<dyn Net>) {
        let renamed = self.label.as_ref().is_some_and(|was| *was != label);
        self.label = Some(label);
        self.net = Some(net);
        if renamed {
            for conn in self.peers.values() {
                conn.send(self.welcome(conn.peer.id));
            }
        }
    }

    /// The devices of the Tailnet in a Collie role, or the paths to
    /// them, changed.
    pub(super) fn roster_changed(
        &mut self,
        peers: Vec<KnownPeer>,
        paths: BTreeMap<DeviceId, PathKind>,
    ) {
        let roster: BTreeMap<DeviceId, KnownPeer> = peers
            .into_iter()
            .filter(|p| p.id != self.host)
            .map(|p| (p.id, p))
            .collect();
        if roster != self.roster {
            let hosts_changed = hosts_in(&roster) != hosts_in(&self.roster);
            self.roster = roster;
            if hosts_changed {
                self.hosts_changed();
            }
        }
        if paths != self.paths {
            for (&peer, conn) in &self.peers {
                let id = conn.peer.id;
                if let Some(kind) = paths.get(&id)
                    && self.paths.get(&id) != Some(kind)
                {
                    conn.send(Control::Notice(Notice::Path(kind.clone())));
                }
                // The remote desktop streams over a direct path only.
                if paths.get(&id) != Some(&PathKind::Direct)
                    && let Some(screens) = &self.screen
                {
                    screens.gone(peer);
                }
            }
            self.paths = paths;
        }
    }

    /// The Tailnet's hosts changed: every peer hears the new ones, and
    /// calls queued for hosts that left are refused. Clients coming and
    /// going concern no one.
    fn hosts_changed(&mut self) {
        let roster = &self.roster;
        self.repos.retain(|host, _| roster.contains_key(host));
        for conn in self.peers.values() {
            conn.send(self.welcome(conn.peer.id));
        }
        let gone: Vec<DeviceId> = self
            .queued
            .keys()
            .filter(|h| !self.is_host(**h))
            .copied()
            .collect();
        for host in gone {
            self.dial_failed(host, "it left the Tailnet");
        }
    }

    /// What a peer hears right after the welcome: how it is reached and,
    /// for a host, this host's repository aliases.
    pub(super) fn greet(&self, conn: &super::front::PeerConn) {
        conn.send(self.welcome(conn.peer.id));
        if let Some(kind) = self.paths.get(&conn.peer.id) {
            conn.send(Control::Notice(Notice::Path(kind.clone())));
        }
        if conn.peer.role == PeerRole::Host {
            conn.send(Control::Notice(Notice::Repos(
                self.config.repos.keys().cloned().collect(),
            )));
        }
    }

    fn is_host(&self, id: DeviceId) -> bool {
        self.roster
            .get(&id)
            .is_some_and(|p| p.role == PeerRole::Host)
    }

    /// The repository aliases a connected host announced.
    pub(super) fn repos_heard(&mut self, host: DeviceId, aliases: Vec<String>) {
        self.repos.insert(host, aliases);
    }

    /// Refuses, here and now, a spawn on `host` naming a repository it
    /// announced no alias for, unless the name is an absolute path.
    pub(super) fn repo_known(&self, host: DeviceId, name: &str) -> Result<(), String> {
        match self.repos.get(&host) {
            Some(aliases) if !aliases.iter().any(|a| a == name) && !absolute_anywhere(name) => {
                Err(format!(
                    "no repository {name} on host {}: its aliases are {}",
                    self.host_label(host),
                    if aliases.is_empty() {
                        "none".to_owned()
                    } else {
                        aliases.join(", ")
                    }
                ))
            }
            _ => Ok(()),
        }
    }

    pub(super) fn host_label(&self, host: DeviceId) -> String {
        self.roster
            .get(&host)
            .map_or_else(|| host.to_string(), |p| p.label.clone())
    }

    // ------------------------------------------------------------ calls

    /// Asks `host`; its reply, or why there is none.
    pub(super) fn call_host(
        &mut self,
        host: DeviceId,
        body: Request,
    ) -> impl Future<Output = Reply> + Send + 'static {
        let (tx, rx) = oneshot::channel();
        if let Some(&peer) = self.hosts.get(&host) {
            self.send_call(peer, body, tx);
        } else if self.is_host(host) {
            let queue = self.queued.entry(host).or_default();
            let first = queue.is_empty();
            queue.push((body, tx));
            if first {
                self.dial(host);
            }
        } else {
            let _ = tx.send(Reply::Refused(Refusal::new(
                Refused::NoSuchHost {
                    host: host.to_string(),
                },
                format!("no Collie host {host} in the Tailnet"),
            )));
        }
        async move {
            rx.await
                .unwrap_or_else(|_| Reply::Refused(Refusal::other("this host let go of the call")))
        }
    }

    fn send_call(&mut self, peer: u64, body: Request, tx: oneshot::Sender<Reply>) {
        self.next_call = self.next_call.wrapping_add(1);
        let id = self.next_call;
        if let Some(conn) = self.peers.get(&peer) {
            conn.send(Control::Request { id, body });
            self.calls.insert(id, (peer, tx));
        } else {
            let _ = tx.send(Reply::Refused(Refusal::new(
                Refused::LinkLost,
                "the connection is gone",
            )));
        }
    }

    fn dial(&self, host: DeviceId) {
        let Some(net) = self.net.clone() else {
            let _ = self.msgs.send(Msg::DialFailed {
                host,
                why: "this host is not on the network yet".to_owned(),
            });
            return;
        };
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            if let Err(why) = net.dial(host).await {
                let _ = msgs.send(Msg::DialFailed { host, why });
            }
        });
    }

    pub(super) fn dial_failed(&mut self, host: DeviceId, why: &str) {
        let label = self.host_label(host);
        for (_, tx) in self.queued.remove(&host).unwrap_or_default() {
            let _ = tx.send(Reply::Refused(Refusal::new(
                Refused::UnreachableHost {
                    host: label.clone(),
                },
                format!("cannot reach host {label}: {why}"),
            )));
        }
    }

    /// A host connected: calls that waited for it go out.
    pub(super) fn host_connected(&mut self, peer: u64, host: DeviceId) {
        self.hosts.insert(host, peer);
        for (body, tx) in self.queued.remove(&host).unwrap_or_default() {
            self.send_call(peer, body, tx);
        }
    }

    /// Peer `peer` is gone: its calls end, and so do its waits. A session
    /// it asked for still starts; only the answer has nowhere to go.
    pub(super) fn host_gone(&mut self, peer: u64) {
        let left: Vec<DeviceId> = self
            .hosts
            .iter()
            .filter(|(_, id)| **id == peer)
            .map(|(host, _)| *host)
            .collect();
        for host in left {
            self.hosts.remove(&host);
            self.repos.remove(&host);
        }
        let lost: Vec<u32> = self
            .calls
            .iter()
            .filter(|(_, (p, _))| *p == peer)
            .map(|(id, _)| *id)
            .collect();
        for id in lost {
            if let Some((_, tx)) = self.calls.remove(&id) {
                let _ = tx.send(Reply::Refused(Refusal::new(
                    Refused::LinkLost,
                    "the connection to the host was lost",
                )));
            }
        }
        // Its waits here end with the link they came on.
        let ended: Vec<super::To> = self
            .waits
            .keys()
            .chain(self.deadlines.keys())
            .filter(|to| matches!(to, super::To::Peer { peer: p, .. } if *p == peer))
            .copied()
            .collect();
        for to in ended {
            self.finish(to);
        }
    }

    /// The reply to one of this host's calls.
    pub(super) fn call_replied(&mut self, peer: u64, id: u32, reply: Reply) {
        if self.calls.get(&id).is_some_and(|(p, _)| *p == peer)
            && let Some((_, tx)) = self.calls.remove(&id)
        {
            let _ = tx.send(reply);
        }
    }

    // ------------------------------------------------------------ probes

    /// Sends a probe down each path (`prefix`, then the path, ending at a
    /// session of another host): the first cycle any of them finds.
    pub(super) fn probe(
        &mut self,
        origin: SessionRef,
        prefix: &[SessionRef],
        paths: Vec<Vec<SessionRef>>,
        hops_left: u8,
        waits: Waits,
    ) -> impl Future<Output = Option<Vec<SessionRef>>> + Send + 'static {
        let deadline = PROBE_HOP * u32::from(hops_left);
        let mut replies = JoinSet::new();
        for path in paths {
            let path: Vec<SessionRef> = prefix.iter().copied().chain(path).collect();
            let target = *path.last().expect("paths are never empty");
            let reply = self.call_host(
                target.host,
                Request::Probe(Probe {
                    origin,
                    target,
                    path,
                    hops_left,
                    settled_only: waits == Waits::Made,
                }),
            );
            replies.spawn(tokio::time::timeout(deadline, reply));
        }
        async move {
            while let Some(reply) = replies.join_next().await {
                if let Ok(Ok(Reply::Probed(Probed::Cycle(cycle)))) = reply {
                    return Some(cycle);
                }
            }
            None
        }
    }

    /// A probe from another host: where do the waits from its target go?
    pub(super) fn probed(&mut self, (peer, id): (u64, u32), probe: &Probe) {
        let Some((target, prefix)) = probe.path.split_last() else {
            return self.replied(peer, id, Reply::Probed(Probed::Clear));
        };
        if *target != probe.target || target.host != self.host || probe.hops_left == 0 {
            return self.replied(peer, id, Reply::Probed(Probed::Clear));
        }
        let waits = if probe.settled_only {
            Waits::Made
        } else {
            Waits::All
        };
        match self
            .arbiter
            .chase(probe.target, probe.origin, prefix, waits)
        {
            Chase::Cycle(path) => {
                let cycle = prefix.iter().copied().chain(path).collect();
                self.replied(peer, id, Reply::Probed(Probed::Cycle(cycle)));
            }
            Chase::Open(paths) if !paths.is_empty() && probe.hops_left > 1 => {
                let probes = self.probe(probe.origin, prefix, paths, probe.hops_left - 1, waits);
                let msgs = self.msgs.clone();
                tokio::spawn(async move {
                    let reply = Reply::Probed(probes.await.map_or(Probed::Clear, Probed::Cycle));
                    let _ = msgs.send(Msg::Replied { peer, id, reply });
                });
            }
            Chase::Open(_) => self.replied(peer, id, Reply::Probed(Probed::Clear)),
        }
    }
}

/// The hosts of a roster, by ID.
fn hosts_in(roster: &BTreeMap<DeviceId, KnownPeer>) -> Vec<KnownPeer> {
    roster
        .values()
        .filter(|p| p.role == PeerRole::Host)
        .cloned()
        .collect()
}
