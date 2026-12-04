//! The daemon's peers (design §4, §6): clients and other hosts, each on
//! its own connection, spoken to over Ch0.
//!
//! - Approvals: every connected client is told of each one that waits,
//!   and every registered device gets a sealed `HIGH` push. The first
//!   decision that reaches the worker wins; the rest of the devices are
//!   told to drop it, on Ch0 and with a `NORMAL` push.
//! - Push registrations are kept in `host_push.db` under the device the
//!   link's `WhoIs` names: no signature binds them, the Tailnet does. One
//!   whose token the push service gave up on is dropped.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use core_ports::{
    Channel, FrameSink as _, PortError, PortResult, PushOutcome, PushPriority, PushSink,
    SealedPush, SplitDuplex as _, Transport, WorkerIpc,
};
use core_schema::codec;
use core_schema::control::{
    Control, KnownPeer, Notice, PeerRole, PendingApproval, PushMessage, PushRegistration, Reply,
    Request,
};
use core_schema::event::{ApprovalResolved, Decision, Event};
use core_schema::ids::{DeviceId, FenceEpoch, RequestId, SessionId, UnixMillis};
use core_schema::worker::{WorkerError, WorkerReply, WorkerRequest};
use tokio::sync::mpsc;

use super::{Daemon, Msg, log, random};
use crate::link::CallError;

/// What a peer's connection reports to the daemon.
#[derive(Debug)]
pub(crate) enum PeerEvent {
    Connected {
        peer: KnownPeer,
        tx: mpsc::UnboundedSender<Control>,
    },
    Frame(Control),
    Gone(String),
}

pub(crate) struct PeerConn {
    pub(crate) peer: KnownPeer,
    tx: mpsc::UnboundedSender<Control>,
}

impl PeerConn {
    pub(super) fn is_client(&self) -> bool {
        self.peer.role == PeerRole::Client
    }

    pub(super) fn send(&self, frame: Control) {
        // A closed channel: the connection is going; its Gone follows.
        let _ = self.tx.send(frame);
    }
}

/// Carries Ch0 of one link: frames from `outbox` go out, frames that
/// come in go to `heard`. When the daemon lets go of the peer, the link
/// is closed.
///
/// # Errors
/// The link failed, or the peer sent something that is not a control
/// frame.
pub(crate) async fn pump<T: Transport>(
    transport: &T,
    mut outbox: mpsc::UnboundedReceiver<Control>,
    heard: impl Fn(Control) + Send,
) -> PortResult<()> {
    let stream = transport.take(Channel::Control)?;
    let (mut sink, source) = stream.split();
    let mut frames = crate::link::Frames::read(source);
    loop {
        tokio::select! {
            frame = outbox.recv() => {
                // The daemon let go of this peer.
                let Some(frame) = frame else { return Ok(()) };
                sink.send(codec::encode(&frame)).await?;
            }
            frame = frames.recv() => {
                let Some(frame) = frame? else { return Ok(()) };
                let frame = codec::decode::<Control>(&frame)
                    .map_err(|e| PortError::Corrupt(e.to_string()))?;
                heard(frame);
            }
        }
    }
}

/// Milliseconds since the Unix epoch.
pub(super) fn now_ms() -> u64 {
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
    pub(super) async fn peer_event(&mut self, id: u64, event: PeerEvent) {
        match event {
            PeerEvent::Connected { peer, tx } => {
                let conn = PeerConn { peer, tx };
                self.greet(&conn);
                if conn.is_client() {
                    self.greet_client(&conn);
                    for approval in self.pending.values() {
                        conn.send(Control::Notice(Notice::Approval(approval.clone())));
                    }
                }
                let host = (conn.peer.role == PeerRole::Host).then_some(conn.peer.id);
                self.peers.insert(id, conn);
                if let Some(host) = host {
                    self.host_connected(id, host);
                }
            }
            PeerEvent::Frame(frame) => self.control(id, frame).await,
            PeerEvent::Gone(why) => {
                self.host_gone(id);
                if let Some(conn) = self.peers.remove(&id) {
                    log(&format!(
                        "{:?} {} ({}) left: {why}",
                        conn.peer.role, conn.peer.label, conn.peer.id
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

    async fn control(&mut self, peer: u64, frame: Control) {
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
                    let device = conn.peer.id;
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
                    let device = conn.peer.id;
                    let reply = self.register_push(device, &registration);
                    self.reply(peer, id, reply);
                }
                Request::Command { session, command } if conn.is_client() => {
                    self.command((peer, id), session, command);
                }
                Request::Create(new) if conn.is_client() => {
                    if let Err(why) = self.create((peer, id), new) {
                        self.reply(peer, id, Reply::Refused(why));
                    }
                }
                Request::Resume { session } if conn.is_client() => {
                    if let Err(why) = self.resume((peer, id), session) {
                        self.reply(peer, id, Reply::Refused(why));
                    }
                }
                Request::Delete { session } if conn.is_client() => {
                    let reply = self.delete(session).await;
                    self.reply(peer, id, reply);
                }
                Request::Search { query, limit } if conn.is_client() => {
                    self.search((peer, id), query, limit);
                }
                // A host speaks for its own sessions only.
                Request::Session {
                    caller,
                    budget,
                    request,
                } if conn.peer.role == PeerRole::Host && caller.host == conn.peer.id => {
                    self.remote_session((peer, id), caller, budget, request);
                }
                Request::Probe(probe) if conn.peer.role == PeerRole::Host => {
                    self.probed((peer, id), &probe);
                }
                _ => self.reply(peer, id, Reply::Refused("not served here".to_owned())),
            },
            Control::Reply { id, body } => self.call_replied(peer, id, body),
            Control::Notice(Notice::Repos(aliases)) if conn.peer.role == PeerRole::Host => {
                let host = conn.peer.id;
                self.repos_heard(host, aliases);
            }
            // The network tells this host whom it reaches and how; approvals
            // are a host's to tell its clients.
            Control::Notice(
                Notice::Welcome(_)
                | Notice::Path(_)
                | Notice::Repos(_)
                | Notice::Approval(_)
                | Notice::Cancel { .. }
                | Notice::Sessions(_)
                | Notice::Session(_)
                | Notice::SessionGone(_)
                | Notice::Agents(_),
            ) => {}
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
        let stored = store_sqlite::PushRegistration {
            device,
            token: registration.token.clone(),
            push_key: registration.push_key,
            kid: registration.kid,
            updated_at: UnixMillis(now_ms()),
        };
        match self.push.register(&stored) {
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
        self.touch(approval.session);
        self.pending.insert(key, approval);
    }

    /// The approval was decided (by `by`, unless it was withdrawn): the
    /// other devices drop it.
    fn cancel(&mut self, session: SessionId, request_id: RequestId, by: Option<DeviceId>) {
        let Some(approval) = self.pending.remove(&(session, request_id)) else {
            self.settled.insert((session, request_id));
            return;
        };
        self.touch(session);
        let notice = Notice::Cancel {
            host: self.host,
            request_id,
        };
        for conn in self
            .peers
            .values()
            .filter(|c| c.is_client() && Some(c.peer.id) != by)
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
                self.touch(session);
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
        let registrations = match self.push.registrations() {
            Ok(registrations) => registrations,
            Err(e) => {
                log(&format!("reading push registrations: {e}"));
                return;
            }
        };
        for registration in registrations {
            let device = registration.device;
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
                if let Err(e) = self.push.token_invalidated(device, token) {
                    log(&format!("dropping a dead push registration: {e}"));
                }
            }
            Ok(PushOutcome::Failed(why)) => log(&format!("the push service refused a push: {why}")),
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
