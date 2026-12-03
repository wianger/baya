//! This host among the others (design §4, §6): the `PeerDirectory`, calls
//! to other hosts, and the probes of edge-chasing deadlock detection.
//!
//! - Every host signs a `HostCard` with where it is reached and the names
//!   of its repositories, and its peers, clients and hosts alike, pass
//!   cards on: each host keeps the newest verified card of every other.
//!   A host revoked by the CRL is forgotten.
//! - A call to a host goes over a connection with it, either one it
//!   opened or one this host dials from its card. Calls wait while the
//!   dial runs; the connection's loss, or a failed dial, refuses them.
//! - A probe follows the waits from a session of this host; where they
//!   lead to another host, it is passed on there, each time with one hop
//!   less and a deadline of 2 s for every hop it may still go. A branch
//!   that runs out of hops or time is no cycle: never a false deadlock.

use std::future::Future;
use std::time::Duration;

use core_ports::{PushSink, WorkerIpc};
use core_schema::codec;
use core_schema::collab::SessionRef;
use core_schema::control::{
    Control, HostCard, Notice, Probe, Probed, Reply, Request, Signature, SignedHostCard,
};
use core_schema::frozen::cert::{AdminCert, DeviceCert};
use core_schema::frozen::hello::Chain;
use core_schema::hex::hex;
use core_schema::ids::{DeviceId, UnixMillis};
use ed25519_dalek::Signer as _;
use net_iroh::{PeerAddr, PeerRole, TrustRing};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use super::front::now_ms;
use super::{Daemon, Msg, log};
use crate::arbiter::Chase;

/// How long one hop of a probe may take.
pub const PROBE_HOP: Duration = Duration::from_secs(2);

/// Checks a card: its chain is a Host of this ring, not revoked, and the
/// host signed it.
fn verify(trust: &TrustRing, signed: &SignedHostCard) -> Result<(), String> {
    let admin = AdminCert::decode(&signed.admin_cert).map_err(|e| e.to_string())?;
    let host = DeviceCert::decode(&signed.host_cert).map_err(|e| e.to_string())?;
    trust
        .clone()
        .verify_chain(
            &Chain::Device(admin, host),
            signed.card.host,
            &[PeerRole::Host],
        )
        .map_err(|e| e.to_string())?;
    let key =
        ed25519_dalek::VerifyingKey::from_bytes(&signed.card.host.0).map_err(|e| e.to_string())?;
    key.verify_strict(
        &signed.card.signed_bytes(),
        &ed25519_dalek::Signature::from_bytes(&signed.signature.to_bytes()),
    )
    .map_err(|_| "the card is not signed by its host".to_owned())
}

/// Where a card says its host is.
fn addr(card: &HostCard) -> PeerAddr {
    PeerAddr {
        id: card.host,
        relays: card.relays.clone(),
        direct: card.direct.iter().filter_map(|a| a.parse().ok()).collect(),
    }
}

impl<I, P> Daemon<I, P>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
    P: PushSink + Clone + 'static,
{
    // ------------------------------------------------------------ directory

    /// The cards this host passes on: its own and every one it keeps.
    pub(super) fn cards_notice(&self) -> Option<Control> {
        let cards: Vec<SignedHostCard> = self
            .card
            .iter()
            .chain(self.directory.values())
            .cloned()
            .collect();
        (!cards.is_empty()).then_some(Control::Notice(Notice::Cards(cards)))
    }

    /// The host's node is reachable at these addresses: its card says so.
    pub(super) fn online(&mut self, relays: Vec<String>, direct: &[std::net::SocketAddr]) {
        let ring = match self.trust.ring() {
            Ok(Some(ring)) => ring,
            Ok(None) => return,
            Err(e) => return log(&format!("reading the host's certificates: {e}")),
        };
        let label = match DeviceCert::decode(&ring.host_cert) {
            Ok(cert) => cert.label.as_str().to_owned(),
            Err(e) => return log(&format!("the kept DeviceCert: {e}")),
        };
        let updated_at = self
            .card
            .as_ref()
            .map_or(0, |c| c.card.updated_at.0 + 1)
            .max(now_ms());
        let card = HostCard {
            host: self.host,
            label: label.clone(),
            relays,
            direct: direct.iter().map(ToString::to_string).collect(),
            repos: self.config.repos.keys().cloned().collect(),
            updated_at: UnixMillis(updated_at),
        };
        let signature = self.key.sign(&card.signed_bytes()).to_bytes();
        self.card = Some(SignedHostCard {
            card,
            admin_cert: ring.admin_cert,
            host_cert: ring.host_cert,
            signature: Signature::from_bytes(signature),
        });
        self.label = Some(label);
        if let Some(notice) = self.cards_notice() {
            for conn in self.peers.values() {
                conn.send(notice.clone());
            }
        }
    }

    /// Cards from peer `from`: the newer ones are kept and passed on.
    pub(super) fn cards_heard(&mut self, from: u64, cards: Vec<SignedHostCard>) {
        let Some(gate) = self.gate.clone() else {
            return;
        };
        let trust = gate.trust();
        let mut news = Vec::new();
        for signed in cards {
            let host = signed.card.host;
            let newer = self
                .directory
                .get(&host)
                .is_none_or(|known| known.card.updated_at < signed.card.updated_at);
            if host == self.host || !newer {
                continue;
            }
            if let Err(why) = verify(&trust, &signed) {
                log(&format!("a card for {} was refused: {why}", hex(&host.0)));
                continue;
            }
            let bytes = codec::encode(&signed);
            if let Err(e) = self
                .trust
                .put_card(&host.0, signed.card.updated_at.0, &bytes)
            {
                log(&format!("keeping a card: {e}"));
            }
            self.directory.insert(host, signed.clone());
            news.push(signed);
        }
        if news.is_empty() {
            return;
        }
        let notice = Control::Notice(Notice::Cards(news));
        for (id, conn) in &self.peers {
            if *id != from {
                conn.send(notice.clone());
            }
        }
    }

    /// The ring changed, or is known at last: hosts it no longer trusts
    /// leave the directory.
    pub(super) fn directory_revoked(&mut self, trust: &TrustRing) {
        let revoked: Vec<DeviceId> = self
            .directory
            .iter()
            .filter(|(_, card)| verify(trust, card).is_err())
            .map(|(id, _)| *id)
            .collect();
        for host in revoked {
            self.directory.remove(&host);
            if let Err(e) = self.trust.forget_card(&host.0) {
                log(&format!("forgetting a revoked host: {e}"));
            }
        }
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
        } else if let Some(card) = self.directory.get(&host) {
            let addr = addr(&card.card);
            let queue = self.queued.entry(host).or_default();
            let first = queue.is_empty();
            queue.push((body, tx));
            if first {
                self.dial(host, addr);
            }
        } else {
            let _ = tx.send(Reply::Refused(format!(
                "no host {} in this host's PeerDirectory",
                hex(&host.0)
            )));
        }
        async move {
            rx.await
                .unwrap_or_else(|_| Reply::Refused("this host let go of the call".to_owned()))
        }
    }

    fn send_call(&mut self, peer: u64, body: Request, tx: oneshot::Sender<Reply>) {
        self.next_call = self.next_call.wrapping_add(1);
        let id = self.next_call;
        if let Some(conn) = self.peers.get(&peer) {
            conn.send(Control::Request { id, body });
            self.calls.insert(id, (peer, tx));
        } else {
            let _ = tx.send(Reply::Refused("the connection is gone".to_owned()));
        }
    }

    fn dial(&self, host: DeviceId, addr: PeerAddr) {
        let Some(gate) = self.gate.clone() else {
            let _ = self.msgs.send(Msg::DialFailed {
                host,
                why: "this host is not on the network yet".to_owned(),
            });
            return;
        };
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            if let Err(why) = gate.dial(addr).await {
                let _ = msgs.send(Msg::DialFailed { host, why });
            }
        });
    }

    pub(super) fn dial_failed(&mut self, host: DeviceId, why: &str) {
        let label = self
            .directory
            .get(&host)
            .map_or_else(|| hex(&host.0), |c| c.card.label.clone());
        for (_, tx) in self.queued.remove(&host).unwrap_or_default() {
            let _ = tx.send(Reply::Refused(format!("cannot reach host {label}: {why}")));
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
        self.hosts.retain(|_, id| *id != peer);
        let lost: Vec<u32> = self
            .calls
            .iter()
            .filter(|(_, (p, _))| *p == peer)
            .map(|(id, _)| *id)
            .collect();
        for id in lost {
            if let Some((_, tx)) = self.calls.remove(&id) {
                let _ = tx.send(Reply::Refused(
                    "the connection to the host was lost".to_owned(),
                ));
            }
        }
        self.waits
            .retain(|to, _| !matches!(to, super::To::Peer { peer: p, .. } if *p == peer));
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
        match self.arbiter.chase(probe.target, probe.origin, prefix) {
            Chase::Cycle(path) => {
                let cycle = prefix.iter().copied().chain(path).collect();
                self.replied(peer, id, Reply::Probed(Probed::Cycle(cycle)));
            }
            Chase::Open(paths) if !paths.is_empty() && probe.hops_left > 1 => {
                let probes = self.probe(probe.origin, prefix, paths, probe.hops_left - 1);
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
