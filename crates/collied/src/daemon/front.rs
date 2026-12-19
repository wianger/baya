//! The daemon's peers (design §4, §6): clients and other hosts, each on
//! its own connection, spoken to over Ch0.
//!
//! - Approvals: every connected client is told of each one that waits.
//!   The first decision that reaches the worker wins; the rest of the
//!   clients are told to drop it. A phone hears of them only over its
//!   links, which it keeps up in the background.

use std::time::{SystemTime, UNIX_EPOCH};

use core_ports::{
    Channel, FrameSink as _, PortError, PortResult, SplitDuplex, Transport, WorkerIpc,
};
use core_schema::cleanup::KeptCleanup;
use core_schema::codec;
use core_schema::control::{
    Control, KnownPeer, Notice, PathKind, PeerRole, PendingApproval, Reply, Request,
};
use core_schema::control::{Refusal, Refused};
use core_schema::event::{ApprovalResolved, Decision, Event};
use core_schema::hex::hex;
use core_schema::ids::{DeviceId, FenceEpoch, RequestId, SessionId, UnixMillis};
use core_schema::worker::{WorkerError, WorkerReply, WorkerRequest};
use tokio::sync::mpsc;

use super::approvals::Told;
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
    Frame(Box<Control>),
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
    outbox: mpsc::UnboundedReceiver<Control>,
    heard: impl Fn(Control) + Send,
) -> PortResult<()> {
    pump_stream(transport.take(Channel::Control)?, outbox, heard).await
}

/// Carries control frames on `stream`, as [`pump`] does on a link's Ch0:
/// also a local client's one stream.
///
/// # Errors
/// The stream failed, or the peer sent something that is not a control
/// frame.
pub(crate) async fn pump_stream<S: SplitDuplex>(
    stream: S,
    mut outbox: mpsc::UnboundedReceiver<Control>,
    heard: impl Fn(Control) + Send,
) -> PortResult<()> {
    let (mut sink, source) = stream.split();
    let mut frames = crate::link::Frames::read(source);
    loop {
        tokio::select! {
            frame = outbox.recv() => {
                // The daemon let go of this peer.
                let Some(frame) = frame else {
                    let _ = sink.finish().await;
                    return Ok(());
                };
                let Some(bytes) = sendable(&frame) else { continue };
                sink.send(bytes).await?;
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

/// `frame` encoded, if it fits one; else a reply becomes a refusal saying
/// so, and anything else is not sent (and is said in the log). Sending it
/// would end the connection.
fn sendable(frame: &Control) -> Option<Vec<u8>> {
    let bytes = codec::encode(frame);
    if bytes.len() <= codec::MAX_FRAME_LEN {
        return Some(bytes);
    }
    let size = bytes.len();
    match frame {
        Control::Reply { id, .. } => Some(codec::encode(&Control::Reply {
            id: *id,
            body: Reply::Refused(Refusal::other(format!(
                "the answer is {size} bytes, more than one frame carries"
            ))),
        })),
        Control::Request { .. } | Control::Notice(_) => {
            log(&format!(
                "not sent: a frame of {size} bytes, more than one carries"
            ));
            None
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
        Err(CallError::TimedOut(after)) => Reply::Refused(silent(after)),
    }
}

/// A worker's call that ran out of time, refused so.
pub(super) fn silent(after: std::time::Duration) -> Refusal {
    Refusal::new(
        Refused::WorkerSilent,
        format!(
            "the session's worker did not answer within {} s; it may yet carry it out",
            after.as_secs()
        ),
    )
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
                    conn.send(Control::Notice(Notice::Approvals(self.approvals.all())));
                }
                let host = (conn.peer.role == PeerRole::Host).then_some(conn.peer.id);
                self.peers.insert(id, conn);
                if let Some(host) = host {
                    self.host_connected(id, host);
                }
            }
            PeerEvent::Frame(frame) => self.control(id, *frame).await,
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

    pub(super) fn reply(&self, peer: u64, id: u32, body: Reply) {
        if let Some(conn) = self.peers.get(&peer) {
            conn.send(Control::Reply { id, body });
        } else if let Some(local) = self.locals.conns.get(&peer) {
            // A closed channel: the client is going; its Gone follows.
            let _ = local.send(Control::Reply { id, body });
        }
    }

    async fn control(&mut self, peer: u64, frame: Control) {
        let Some(conn) = self.peers.get(&peer) else {
            return;
        };
        match frame {
            Control::Request { id, body } => {
                let body = if conn.is_client() {
                    match self.lifecycle((peer, id), body).await {
                        Some(body) => body,
                        None => return,
                    }
                } else {
                    body
                };
                let Some(conn) = self.peers.get(&peer) else {
                    return;
                };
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
                    Request::ScreenStart if conn.is_client() => {
                        let direct = self.paths.get(&conn.peer.id) == Some(&PathKind::Direct);
                        self.screen_start((peer, id), direct);
                    }
                    Request::ScreenPair { hold, pin, attempt } if conn.is_client() => {
                        let pairing = core_ports::ScreenPairing {
                            pin,
                            attempt,
                            device: conn.peer.id,
                            label: conn.peer.label.clone(),
                            addrs: conn.peer.addrs.clone(),
                        };
                        self.screen_call(peer, id, |screens| screens.pair((peer, hold), pairing));
                    }
                    Request::ScreenStop { hold } if conn.is_client() => {
                        self.screen_call(peer, id, |screens| screens.stop(peer, hold));
                    }
                    // A host speaks for its own sessions only.
                    Request::Session {
                        caller,
                        budget,
                        request,
                        asked,
                    } if conn.peer.role == PeerRole::Host && caller.host == conn.peer.id => {
                        self.remote_session((peer, id, asked), caller, budget, request);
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

    /// A client's request about the host's sessions, their creation, their
    /// finding and their end: `Some(request)` when it is another.
    pub(super) async fn lifecycle(
        &mut self,
        (peer, id): (u64, u32),
        body: Request,
    ) -> Option<Request> {
        // Deleting, landing or discarding waits for its shell to settle.
        if let Request::Delete { session, .. }
        | Request::Land { session, .. }
        | Request::Discard { session, .. } = &body
            && self.held_for_shell((peer, id), *session, &body)
        {
            return None;
        }
        match body {
            Request::OpenShell { session, size } => {
                if let Err(why) = self.open_shell((peer, id), session, size) {
                    self.reply(peer, id, Reply::Refused(why));
                }
            }
            Request::Create(new) => {
                if let Err(why) = self.create((peer, id), new) {
                    self.reply(peer, id, Reply::Refused(why));
                }
            }
            Request::Resume { session } => {
                if let Err(why) = self.resume((peer, id), session) {
                    self.reply(peer, id, Reply::Refused(why));
                }
            }
            Request::Delete {
                session,
                stop_shells,
            } => self.delete_asked((peer, id), session, stop_shells).await,
            Request::RetryShellCleanup { session } => {
                self.retry_shell_cleanup((peer, id), session);
            }
            Request::LookUpShellCleanup { session } => {
                self.look_up_shell_cleanup((peer, id), session);
            }
            Request::Rename { session, title } => {
                if let Err(why) = self.rename((peer, id), session, title) {
                    self.reply(peer, id, Reply::Refused(why));
                }
            }
            Request::Search { query, limit } => {
                self.search((peer, id), query, limit);
            }
            Request::Importable { agent, only } => {
                if let Err(why) = self.importable((peer, id), agent, only) {
                    self.reply(peer, id, Reply::Refused(why));
                }
            }
            Request::Import {
                agent,
                agent_session,
                only,
            } => {
                if let Err(why) = self.import((peer, id), agent, agent_session, only) {
                    self.reply(peer, id, Reply::Refused(why));
                }
            }
            Request::Changes { session, more_of } => {
                self.changes((peer, id), session, more_of);
            }
            Request::Files {
                session,
                query,
                limit,
            } => self.files((peer, id), session, query, limit),
            Request::Land {
                session,
                at,
                message,
                integrate,
                stop_shells,
            } => {
                let how = (at, message, integrate);
                if let Err(why) = self.land((peer, id), session, how, stop_shells) {
                    self.reply(peer, id, Reply::Refused(why));
                }
            }
            Request::Discard {
                session,
                accept,
                stop_shells,
            } => {
                if let Err(why) = self.discard((peer, id), session, accept, stop_shells) {
                    self.reply(peer, id, Reply::Refused(why));
                }
            }
            Request::CreateRun(new) => self.create_run((peer, id), new),
            Request::CancelRun { run } => {
                let reply = self.cancel_run(run).await;
                self.reply(peer, id, reply);
            }
            Request::RunSummary { run } => self.run_summary((peer, id), run),
            Request::ForgetRun { run } => {
                let reply = self.forget_run(run).await;
                self.reply(peer, id, reply);
            }
            other => return Some(other),
        }
        None
    }

    /// A client starts streaming the host's screen; `direct`: it is
    /// reached by a direct path. A stream through a relay starves Ch0 and
    /// shows nothing (design §8): direct paths only.
    fn screen_start(&mut self, (peer, id): (u64, u32), direct: bool) {
        if direct {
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

    /// A client deletes `session`, its companions tagged in `stop_shells`
    /// stopped.
    async fn delete_asked(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        stop_shells: Vec<String>,
    ) {
        // Gone already: its companions are seen to again, as its delete
        // named them.
        if !self.members.contains_key(&session) {
            return self.delete_shells_again((peer, id), session, &stop_shells);
        }
        // What becomes of its shells is kept before it goes: a host that
        // stops meanwhile carries on as it starts again.
        let kept = KeptCleanup::asked(session, stop_shells, UnixMillis(now_ms()));
        if let Err(e) = self.records.put_cleanup(kept.clone()).await {
            return self.reply(
                peer,
                id,
                Reply::Refused(Refusal::other(format!(
                    "what to do with its shells cannot be kept: {e}"
                ))),
            );
        }
        match self.delete(session).await {
            Reply::Done => self.delete_shells((peer, id), kept),
            refused => {
                // Not deleted: nothing is to be done to its shells.
                if let Err(e) = self.records.remove_cleanup(session).await {
                    log(&format!(
                        "a cleanup kept for {}, not deleted, stays until the next start: {e}",
                        hex(&session.0)
                    ));
                }
                self.reply(peer, id, refused);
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
                asked,
            } if role == PeerRole::Host && caller.host == id => {
                self.withdrawn(peer, caller, target, &cycle, &asked);
            }
            Notice::CancelWait { caller, asked } if role == PeerRole::Host && caller.host == id => {
                self.cancelled(peer, asked);
            }
            // The network tells this host whom it reaches and how; approvals
            // are a host's to tell its clients.
            Notice::Welcome(_)
            | Notice::Path(_)
            | Notice::Repos(_)
            | Notice::Approvals(_)
            | Notice::Approval(_)
            | Notice::Cancel { .. }
            | Notice::Ready
            | Notice::Companion { .. }
            | Notice::ShellCleanup { .. }
            | Notice::Sessions { .. }
            | Notice::Session(_)
            | Notice::SessionGone(_)
            | Notice::Runs { .. }
            | Notice::Run(_)
            | Notice::RunGone(_)
            | Notice::Agents(_)
            | Notice::Withdraw { .. }
            | Notice::CancelWait { .. } => {}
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
        let told = match event {
            Event::ApprovalRequested(requested) => self.approvals.asked(PendingApproval {
                host: self.host,
                session,
                request_id: requested.request_id,
                fence_epoch: requested.fence_epoch,
                context: requested.context.clone(),
            }),
            Event::ApprovalResolved(ApprovalResolved { request_id, .. }) => {
                self.approvals.decided(session, *request_id)
            }
            _ => None,
        };
        self.tell_approvals(told);
    }

    /// Tells every device what it must show or take down. A device shows a
    /// question in several places (a list, a session, a notification), and
    /// answering in one must take it from the others: the host's word is
    /// the one source, also for the device that decided.
    pub(super) fn tell_approvals(&mut self, told: impl IntoIterator<Item = Told>) {
        for told in told {
            let (session, notice) = match told {
                Told::Ask(approval) => (approval.session, Notice::Approval(*approval)),
                Told::Cancel {
                    session,
                    request_id,
                } => (
                    session,
                    Notice::Cancel {
                        host: self.host,
                        request_id,
                    },
                ),
            };
            for conn in self.peers.values().filter(|c| c.is_client()) {
                conn.send(Control::Notice(notice.clone()));
            }
            self.touch(session);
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
