//! The daemon's peers (design §4, §6): clients and other hosts, each on
//! its own connection, spoken to over Ch0.
//!
//! - Approvals: every connected client is told of each one that waits,
//!   and every registered device gets a sealed `HIGH` push. The first
//!   decision that reaches the worker wins; the rest of the devices are
//!   told to drop it, on Ch0 and with a `NORMAL` push.
//! - Push registrations are bound to the device's key and kept in
//!   `host_trust.db`; one whose token the push service gave up on is
//!   dropped.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use core_ports::{
    Channel, FrameSink as _, FrameSource as _, PortError, PortResult, PushOutcome, PushPriority,
    PushSink, SealedPush, SplitDuplex as _, Transport, WorkerIpc,
};
use core_schema::codec;
use core_schema::control::{
    Control, Notice, PendingApproval, PushMessage, PushRegistration, Reply, Request,
};
use core_schema::event::{ApprovalResolved, Decision, Event};
use core_schema::ids::{DeviceId, FenceEpoch, RequestId, SessionId};
use core_schema::worker::{WorkerError, WorkerReply, WorkerRequest};
use net_iroh::{Peer, PeerRole};
use tokio::sync::mpsc;

use super::{Daemon, Msg, log, random, ring};
use crate::link::CallError;

/// What a peer's connection reports to the daemon.
#[derive(Debug)]
pub(crate) enum PeerEvent {
    Connected {
        peer: Peer,
        tx: mpsc::UnboundedSender<Control>,
    },
    Frame(Control),
    Gone(String),
}

pub(crate) struct PeerConn {
    pub(crate) peer: Peer,
    tx: mpsc::UnboundedSender<Control>,
}

impl PeerConn {
    fn is_client(&self) -> bool {
        matches!(self.peer.role, PeerRole::Client | PeerRole::Admin)
    }

    pub(super) fn send(&self, frame: Control) {
        // A closed channel: the connection is going; its Gone follows.
        let _ = self.tx.send(frame);
    }
}

/// Carries Ch0 of one connection: frames from `outbox` go out, frames
/// that come in go to `heard`. The side that dialed opens the stream.
///
/// # Errors
/// The connection failed, or the peer sent something that is not a
/// control frame.
pub(crate) async fn pump<T: Transport>(
    transport: T,
    dialed: bool,
    mut outbox: mpsc::UnboundedReceiver<Control>,
    heard: impl Fn(Control) + Send,
) -> PortResult<()> {
    let stream = if dialed {
        transport.open(Channel::Control).await?
    } else {
        loop {
            match transport.accept().await? {
                (Channel::Control, stream) => break stream,
                // Nothing else is served yet: the stream is dropped.
                (_, other) => drop(other),
            }
        }
    };
    let (mut sink, mut source) = stream.split();
    loop {
        tokio::select! {
            frame = outbox.recv() => {
                // The daemon let go of this peer.
                let Some(frame) = frame else { return Ok(()) };
                sink.send(codec::encode(&frame)).await?;
            }
            frame = source.recv() => {
                let Some(frame) = frame? else { return Ok(()) };
                let frame = codec::decode::<Control>(&frame)
                    .map_err(|e| PortError::Corrupt(e.to_string()))?;
                heard(frame);
            }
        }
    }
}

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// What is left of an approval's time, if anything.
fn remaining(approval: &PendingApproval) -> Option<Duration> {
    approval
        .context
        .expires_at
        .0
        .checked_sub(now_ms())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

fn resolve_reply(result: Result<WorkerReply, CallError>) -> Reply {
    match result {
        Ok(WorkerReply::Resolved) => Reply::Resolved,
        Ok(other) => Reply::Refused(format!("unexpected answer {other:?}")),
        Err(CallError::Worker(WorkerError::Stale | WorkerError::AlreadyResolved)) => Reply::Stale,
        Err(CallError::Worker(WorkerError::NotFound)) => {
            Reply::Refused("no such approval".to_owned())
        }
        Err(CallError::Worker(e)) => Reply::Refused(format!("{e:?}")),
        Err(CallError::Gone) => Reply::Refused("the session's worker is gone".to_owned()),
    }
}

impl<I, P> Daemon<I, P>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
    P: PushSink + Clone + 'static,
{
    pub(super) fn peer_event(&mut self, id: u64, event: PeerEvent) {
        match event {
            PeerEvent::Connected { peer, tx } => {
                let conn = PeerConn { peer, tx };
                if let Some(notice) = self
                    .gate
                    .as_ref()
                    .and_then(|g| ring::crl_notice(&g.trust()))
                {
                    conn.send(notice);
                }
                if let Some(cards) = self.cards_notice() {
                    conn.send(cards);
                }
                if conn.is_client() {
                    for approval in self.pending.values() {
                        conn.send(Control::Notice(Notice::Approval(approval.clone())));
                    }
                }
                let host = (conn.peer.role == PeerRole::Host).then_some(conn.peer.device);
                self.peers.insert(id, conn);
                if let Some(host) = host {
                    self.host_connected(id, host);
                }
            }
            PeerEvent::Frame(frame) => self.control(id, frame),
            PeerEvent::Gone(why) => {
                self.host_gone(id);
                if let Some(conn) = self.peers.remove(&id) {
                    log(&format!(
                        "{:?} {} left: {why}",
                        conn.peer.role,
                        core_schema::hex::hex(&conn.peer.device.0)
                    ));
                }
            }
        }
    }

    fn reply(&self, peer: u64, id: u32, body: Reply) {
        if let Some(conn) = self.peers.get(&peer) {
            conn.send(Control::Reply { id, body });
        }
    }

    fn control(&mut self, peer: u64, frame: Control) {
        let Some(conn) = self.peers.get(&peer) else {
            return;
        };
        match frame {
            Control::Request { id, body } => match body {
                Request::Resolve {
                    session,
                    request_id,
                    fence_epoch,
                    decision,
                } if conn.is_client() => {
                    let device = conn.peer.device;
                    self.resolve(
                        peer,
                        id,
                        device,
                        session,
                        (request_id, fence_epoch),
                        decision,
                    );
                }
                Request::RegisterPush(registration) if conn.is_client() => {
                    let device = conn.peer.device;
                    let reply = self.register_push(device, &registration);
                    self.reply(peer, id, reply);
                }
                // A host speaks for its own sessions only.
                Request::Session {
                    caller,
                    budget,
                    request,
                } if conn.peer.role == PeerRole::Host && caller.host == conn.peer.device => {
                    self.remote_session((peer, id), caller, budget, request);
                }
                Request::Probe(probe) if conn.peer.role == PeerRole::Host => {
                    self.probed((peer, id), &probe);
                }
                _ => self.reply(peer, id, Reply::Refused("not served here".to_owned())),
            },
            Control::Reply { id, body } => self.call_replied(peer, id, body),
            Control::Notice(Notice::Crl { crl, issuers }) => self.crl_heard(peer, &crl, &issuers),
            Control::Notice(Notice::Cards(cards)) => self.cards_heard(peer, cards),
            // Approvals are a host's to tell its clients.
            Control::Notice(Notice::Approval(_) | Notice::Cancel { .. }) => {}
        }
    }

    fn resolve(
        &self,
        peer: u64,
        id: u32,
        device: DeviceId,
        session: SessionId,
        (request_id, fence_epoch): (RequestId, FenceEpoch),
        decision: Decision,
    ) {
        let Some(link) = self.link(session).cloned() else {
            self.reply(
                peer,
                id,
                Reply::Refused("the session's worker is not connected".to_owned()),
            );
            return;
        };
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let result = link
                .call(WorkerRequest::Resolve {
                    request_id,
                    fence_epoch,
                    by_device: device,
                    decision,
                })
                .await;
            let _ = msgs.send(Msg::Replied {
                peer,
                id,
                reply: resolve_reply(result),
            });
        });
    }

    pub(super) fn replied(&self, peer: u64, id: u32, reply: Reply) {
        self.reply(peer, id, reply);
    }

    fn register_push(&mut self, device: DeviceId, registration: &PushRegistration) -> Reply {
        let signed = PushRegistration::signed_bytes(
            &device,
            &registration.token,
            &registration.push_key,
            &registration.kid,
        );
        let bound = ed25519_dalek::VerifyingKey::from_bytes(&device.0).is_ok_and(|key| {
            key.verify_strict(
                &signed,
                &ed25519_dalek::Signature::from_bytes(&registration.binding.to_bytes()),
            )
            .is_ok()
        });
        if !bound {
            return Reply::Refused("the binding is not signed by this device".to_owned());
        }
        let stored = store_sqlite::PushRegistration {
            device: device.0,
            token: registration.token.clone(),
            push_key: registration.push_key,
            kid: registration.kid,
            binding: registration.binding.to_bytes().to_vec(),
        };
        match self.trust.register(&stored) {
            Ok(()) => Reply::Registered,
            Err(e) => {
                log(&format!("recording a push registration: {e}"));
                Reply::Refused("the registration could not be stored".to_owned())
            }
        }
    }

    // ------------------------------------------------------------ approvals

    /// An event of `session`'s, as it was persisted.
    pub(super) fn approval_event(&mut self, session: SessionId, event: &Event) {
        match event {
            Event::ApprovalRequested(requested) => {
                let approval = PendingApproval {
                    host: self.host,
                    session,
                    request_id: requested.request_id,
                    fence_epoch: requested.fence_epoch,
                    context: requested.context.clone(),
                };
                self.ask(approval);
            }
            Event::ApprovalResolved(ApprovalResolved {
                request_id,
                by_device,
                ..
            }) => self.cancel(session, *request_id, *by_device),
            _ => {}
        }
    }

    fn ask(&mut self, approval: PendingApproval) {
        let key = (approval.session, approval.request_id);
        if self.pending.contains_key(&key) {
            return;
        }
        for conn in self.peers.values().filter(|c| c.is_client()) {
            conn.send(Control::Notice(Notice::Approval(approval.clone())));
        }
        if let Some(left) = remaining(&approval) {
            let message = PushMessage::Approval {
                approval: approval.clone(),
                ttl_secs: u32::try_from(left.as_secs()).unwrap_or(u32::MAX),
            };
            self.push(&message, PushPriority::High, left, None);
        }
        self.pending.insert(key, approval);
    }

    /// The approval was decided (by `by`, unless it was withdrawn): the
    /// other devices drop it.
    fn cancel(&mut self, session: SessionId, request_id: RequestId, by: Option<DeviceId>) {
        let Some(approval) = self.pending.remove(&(session, request_id)) else {
            self.settled.insert((session, request_id));
            return;
        };
        let notice = Notice::Cancel {
            host: self.host,
            request_id,
        };
        for conn in self
            .peers
            .values()
            .filter(|c| c.is_client() && Some(c.peer.device) != by)
        {
            conn.send(Control::Notice(notice.clone()));
        }
        if let Some(left) = remaining(&approval) {
            let message = PushMessage::Cancel {
                host: self.host,
                request_id,
            };
            self.push(&message, PushPriority::Normal, left, by);
        }
    }

    /// What the log says is pending, found when `session`'s worker
    /// connects: anything this host still shows that the log does not is
    /// over.
    pub(super) fn pending_found(&mut self, session: SessionId, approvals: Vec<PendingApproval>) {
        let gone: Vec<RequestId> = self
            .pending
            .keys()
            .filter(|(s, r)| *s == session && !approvals.iter().any(|a| a.request_id == *r))
            .map(|(_, r)| *r)
            .collect();
        for request_id in gone {
            self.cancel(session, request_id, None);
        }
        for approval in approvals {
            let key = (approval.session, approval.request_id);
            if !self.pending.contains_key(&key) {
                // Pushed when it was asked, before this daemon started.
                for conn in self.peers.values().filter(|c| c.is_client()) {
                    conn.send(Control::Notice(Notice::Approval(approval.clone())));
                }
                self.pending.insert(key, approval);
            }
        }
    }

    /// `session`'s worker died: its questions can no longer be answered.
    pub(super) fn approvals_gone(&mut self, session: SessionId) {
        let gone: Vec<RequestId> = self
            .pending
            .keys()
            .filter(|(s, _)| *s == session)
            .map(|(_, r)| *r)
            .collect();
        for request_id in gone {
            self.cancel(session, request_id, None);
        }
    }

    // ------------------------------------------------------------ pushes

    /// Seals `message` for every registered device but `except`.
    fn push(
        &self,
        message: &PushMessage,
        priority: PushPriority,
        ttl: Duration,
        except: Option<DeviceId>,
    ) {
        let registrations = match self.trust.registrations() {
            Ok(registrations) => registrations,
            Err(e) => {
                log(&format!("reading push registrations: {e}"));
                return;
            }
        };
        for registration in registrations {
            let device = DeviceId(registration.device);
            if Some(device) == except {
                continue;
            }
            let ct = match push_seal::seal(
                message,
                &registration.push_key,
                &registration.kid,
                &random(),
            ) {
                Ok(ct) => ct,
                Err(e) => {
                    log(&format!("sealing a push: {e}"));
                    continue;
                }
            };
            let push = SealedPush {
                device,
                token: registration.token.clone(),
                priority,
                ttl,
                kid: registration.kid,
                ct,
            };
            let sink = self.push_sink.clone();
            let msgs = self.msgs.clone();
            tokio::spawn(async move {
                let token = push.token.clone();
                let outcome = sink.send(push).await;
                let _ = msgs.send(Msg::Pushed {
                    device,
                    token,
                    outcome,
                });
            });
        }
    }

    pub(super) fn pushed(
        &mut self,
        device: DeviceId,
        token: &str,
        outcome: PortResult<PushOutcome>,
    ) {
        match outcome {
            Ok(PushOutcome::Delivered) => {}
            Ok(PushOutcome::TokenInvalidated) => {
                if let Err(e) = self.trust.token_invalidated(&device.0, token) {
                    log(&format!("dropping a dead push registration: {e}"));
                }
            }
            Err(e) => log(&format!("a push failed: {e}")),
        }
    }
}

/// The approvals of a session's log still waiting for a decision.
pub(crate) fn pending_in(
    host: DeviceId,
    session: SessionId,
    events: &[Event],
) -> Vec<PendingApproval> {
    let resolved: std::collections::BTreeSet<RequestId> = events
        .iter()
        .filter_map(|e| match e {
            Event::ApprovalResolved(r) => Some(r.request_id),
            _ => None,
        })
        .collect();
    events
        .iter()
        .filter_map(|e| match e {
            Event::ApprovalRequested(r) if !resolved.contains(&r.request_id) => {
                Some(PendingApproval {
                    host,
                    session,
                    request_id: r.request_id,
                    fence_epoch: r.fence_epoch,
                    context: r.context.clone(),
                })
            }
            _ => None,
        })
        .collect()
}
