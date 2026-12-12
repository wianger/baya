//! The daemon's peers (design §4, §6): clients and other hosts, each on
//! its own connection, spoken to over Ch0.
//!
//! - Approvals: every connected client is told of each one that waits.
//!   The first decision that reaches the worker wins; the rest of the
//!   clients are told to drop it. A phone hears of them only over its
//!   links, which it keeps up in the background.

use std::time::{SystemTime, UNIX_EPOCH};

use core_ports::{
    Channel, FrameSink as _, PortError, PortResult, SplitDuplex as _, Transport, WorkerIpc,
};
use core_schema::codec;
use core_schema::control::{
    Control, KnownPeer, Notice, PathKind, PeerRole, PendingApproval, Reply, Request,
};
use core_schema::control::{Refusal, Refused};
use core_schema::event::{ApprovalResolved, Decision, Event};
use core_schema::ids::{DeviceId, FenceEpoch, RequestId, SessionId};
use core_schema::worker::{WorkerError, WorkerReply, WorkerRequest};
use tokio::sync::mpsc;

use super::{Daemon, Msg, log};
use crate::link::CallError;
use crate::screen::Screens;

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

fn resolve_reply(result: Result<WorkerReply, CallError>) -> Reply {
    match result {
        Ok(WorkerReply::Resolved) => Reply::Resolved,
        Ok(other) => Reply::Refused(Refusal::other(format!("unexpected answer {other:?}"))),
        Err(CallError::Worker(WorkerError::Stale | WorkerError::AlreadyResolved)) => Reply::Stale,
        Err(CallError::Worker(WorkerError::NotFound)) => {
            Reply::Refused(Refusal::new(Refused::NoSuchApproval, "no such approval"))
        }
        Err(CallError::Worker(e)) => Reply::Refused(Refusal::other(format!("{e:?}"))),
        Err(CallError::Gone) => Reply::Refused(Refusal::new(
            Refused::WorkerGone,
            "the session's worker is gone",
        )),
    }
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    pub(super) async fn peer_event(&mut self, id: u64, event: PeerEvent) {
        match event {
            PeerEvent::Connected { peer, tx } => {
                let conn = PeerConn { peer, tx };
                self.greet(&conn);
                if conn.is_client() {
                    self.greet_client(&conn);
                    conn.send(Control::Notice(Notice::Approvals(
                        self.pending.values().cloned().collect(),
                    )));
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
                if let Some(screens) = &self.screen {
                    screens.gone(id);
                }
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
            Control::Request { id, body } => {
                match body {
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
                    Request::ScreenStart if conn.is_client() => {
                        // A stream through a relay starves Ch0 and shows
                        // nothing (design §8): direct paths only.
                        if self.paths.get(&conn.peer.id) == Some(&PathKind::Direct) {
                            self.screen_call(peer, id, |screens| screens.start(peer));
                        } else {
                            self.reply(
                                peer,
                                id,
                                Reply::Refused(Refusal::new(
                                    Refused::DirectPathOnly,
                                    "the remote desktop streams over a direct path only",
                                )),
                            );
                        }
                    }
                    Request::ScreenPair { pin } if conn.is_client() => {
                        let (name, addrs) = (conn.peer.label.clone(), conn.peer.addrs.clone());
                        self.screen_call(peer, id, |screens| screens.pair(peer, pin, name, addrs));
                    }
                    Request::ScreenStop if conn.is_client() => {
                        self.screen_call(peer, id, |screens| screens.stop(peer));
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
                    _ => self.reply(
                        peer,
                        id,
                        Reply::Refused(Refusal::new(Refused::NotServed, "not served here")),
                    ),
                }
            }
            Control::Reply { id, body } => self.call_replied(peer, id, body),
            Control::Notice(notice) => {
                let from = (conn.peer.role, conn.peer.id);
                self.notice(peer, from, notice);
            }
        }
    }

    /// A notice from peer `peer`, of role and ID `from`.
    fn notice(&mut self, peer: u64, (role, id): (PeerRole, DeviceId), notice: Notice) {
        match notice {
            Notice::Repos(aliases) if role == PeerRole::Host => self.repos_heard(id, aliases),
            Notice::Withdraw {
                caller,
                target,
                cycle,
            } if role == PeerRole::Host && caller.host == id => {
                self.withdrawn(peer, caller, target, &cycle);
            }
            // The network tells this host whom it reaches and how; approvals
            // are a host's to tell its clients.
            Notice::Welcome(_)
            | Notice::Path(_)
            | Notice::Repos(_)
            | Notice::Approvals(_)
            | Notice::Approval(_)
            | Notice::Cancel { .. }
            | Notice::Sessions(_)
            | Notice::Session(_)
            | Notice::SessionGone(_)
            | Notice::Agents(_)
            | Notice::Withdraw { .. } => {}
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
                Reply::Refused(Refusal::new(
                    Refused::WorkerGone,
                    "the session's worker is not connected",
                )),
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

    /// Asks the screen actor now and replies once it answers; a host
    /// without a remote desktop refuses at once.
    fn screen_call<F>(&self, peer: u64, id: u32, call: impl FnOnce(&Screens) -> F)
    where
        F: Future<Output = Reply> + Send + 'static,
    {
        let Some(screens) = &self.screen else {
            self.reply(
                peer,
                id,
                Reply::Refused(Refusal::new(
                    Refused::NoScreen,
                    "this host has no remote desktop",
                )),
            );
            return;
        };
        let msgs = self.msgs.clone();
        let asked = call(screens);
        tokio::spawn(async move {
            let reply = asked.await;
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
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
            Event::ApprovalResolved(ApprovalResolved { request_id, .. }) => {
                self.cancel(session, *request_id);
            }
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
        self.touch(approval.session);
        self.pending.insert(key, approval);
    }

    /// The approval was decided or withdrawn: every device drops it, the
    /// one that decided too. A device shows a question in several places
    /// (a list, a session, a notification), and answering in one must
    /// take it from the others; the host's word is the one source.
    fn cancel(&mut self, session: SessionId, request_id: RequestId) {
        if self.pending.remove(&(session, request_id)).is_none() {
            self.settled.insert((session, request_id));
            return;
        }
        self.touch(session);
        let notice = Notice::Cancel {
            host: self.host,
            request_id,
        };
        for conn in self.peers.values().filter(|c| c.is_client()) {
            conn.send(Control::Notice(notice.clone()));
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
            self.cancel(session, request_id);
        }
        for approval in approvals {
            let key = (approval.session, approval.request_id);
            if !self.pending.contains_key(&key) {
                // Asked before this daemon started.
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
            self.cancel(session, request_id);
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
