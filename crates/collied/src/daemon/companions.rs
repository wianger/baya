//! Companion shells, as the actor decides them (round M, M6): one
//! operation per session at a time, which everyone asking meanwhile joins;
//! the runtime's part is [`crate::shells`], run off the actor. Deleting,
//! landing or discarding a session waits until its shell's operation has
//! settled, then goes on as asked.

use std::sync::Arc;

use core_schema::collab::WorkspaceMode;
use core_schema::control::{
    Control, Notice, Refusal, Refused, Reply, Request, ShellCleanup, ShellOutcome,
};
use core_schema::hex::hex;
use core_schema::ids::SessionId;
use core_schema::term::TermSize;

use super::{Daemon, Msg, log};
use crate::shells::{Provide, Shells};

/// Whether a session being started gets its companion shell once it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShellPlan {
    /// Imports, resumes and sessions agents start for themselves.
    Skip,
    /// A session a person started, or a run's member: at this size, if
    /// the client knew it.
    Provide(Option<TermSize>),
}

/// Who hears how a shell operation came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Waiter {
    /// The client that created the session: told with
    /// [`Notice::Companion`].
    Creator(u64),
    /// A client's [`Request::OpenShell`].
    Asked(u64, u32),
}

/// A session's shell operation under way.
#[derive(Debug, Default)]
pub(super) struct ShellOp {
    generation: u64,
    waiters: Vec<Waiter>,
    /// Lifecycle requests held until it settles.
    held: Vec<(u64, u32, Request)>,
}

/// The shell side of the daemon: the runtime's part, and what is under way.
#[derive(Default)]
pub(super) struct Companions {
    shells: Option<Arc<dyn Shells>>,
    ops: std::collections::BTreeMap<SessionId, ShellOp>,
    next: u64,
}

impl std::fmt::Debug for Companions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Companions")
            .field("shells", &self.shells.is_some())
            .field("ops", &self.ops)
            .finish_non_exhaustive()
    }
}

impl Companions {
    pub(super) fn with(shells: Arc<dyn Shells>) -> Self {
        Self {
            shells: Some(shells),
            ..Self::default()
        }
    }
}

impl<I> Daemon<I>
where
    I: core_ports::WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    /// A session started as `plan` says now runs: its shell is started,
    /// whatever its first prompt comes to, and `creator` hears how.
    pub(super) fn provide_shell(
        &mut self,
        session: SessionId,
        plan: ShellPlan,
        creator: Option<u64>,
    ) {
        let ShellPlan::Provide(size) = plan else {
            return;
        };
        let waiters = creator.map(Waiter::Creator).into_iter().collect();
        if let Err(why) = self.shell_op(session, size, waiters) {
            log(&format!("no shell for {}: {}", hex(&session.0), why.detail));
        }
    }

    /// A client asks for a session's shell.
    pub(super) fn open_shell(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        size: Option<TermSize>,
    ) -> Result<(), Refusal> {
        self.shell_op(session, size, vec![Waiter::Asked(peer, id)])
    }

    /// Starts `session`'s shell operation, or has `waiters` join the one
    /// under way.
    fn shell_op(
        &mut self,
        session: SessionId,
        size: Option<TermSize>,
        waiters: Vec<Waiter>,
    ) -> Result<(), Refusal> {
        if let Some(op) = self.companions.ops.get_mut(&session) {
            op.waiters.extend(waiters);
            return Ok(());
        }
        let Some(member) = self.members.get(&session) else {
            return Err(Refusal::new(
                Refused::NoSuchSession,
                "no such session on this host",
            ));
        };
        if member.workspace.mode == WorkspaceMode::Snapshot {
            return Err(Refusal::new(
                Refused::NoShellHere,
                "a snapshot's workspace is the run's copy: no shell is made in it",
            ));
        }
        if let Some(reserved) = self.reserved.get(&session) {
            return Err(reserved.refusal());
        }
        let Some(shells) = self.companions.shells.clone() else {
            return Err(Refusal::new(
                Refused::NotServed,
                "this host has no terminals",
            ));
        };
        self.companions.next += 1;
        let generation = self.companions.next;
        self.companions.ops.insert(
            session,
            ShellOp {
                generation,
                waiters,
                held: Vec::new(),
            },
        );
        let ask = Provide {
            session,
            cwd: member.workspace.path.clone(),
            size: size.unwrap_or(TermSize::DEFAULT),
        };
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let outcome = shells.provide(ask).await;
            let _ = msgs.send(Msg::Shell {
                session,
                generation,
                outcome,
            });
        });
        Ok(())
    }

    /// A shell operation came out as `outcome`: everyone waiting hears,
    /// and what was held goes on.
    pub(super) async fn shell_settled(
        &mut self,
        session: SessionId,
        generation: u64,
        outcome: ShellOutcome,
    ) {
        if self
            .companions
            .ops
            .get(&session)
            .is_none_or(|op| op.generation != generation)
        {
            return;
        }
        let Some(op) = self.companions.ops.remove(&session) else {
            return;
        };
        match &outcome {
            ShellOutcome::Opened {
                created: true,
                term,
            } => {
                log(&format!("shell {} for {}", term.0, hex(&session.0)));
            }
            ShellOutcome::Failed(why) => log(&format!("no shell for {}: {why}", hex(&session.0))),
            ShellOutcome::Unknown => log(&format!(
                "the shell for {} was not answered in time: it may still start",
                hex(&session.0)
            )),
            ShellOutcome::Opened { .. } | ShellOutcome::Choose(_) => {}
        }
        for waiter in op.waiters {
            match waiter {
                Waiter::Asked(peer, id) => self.reply(peer, id, Reply::Shell(outcome.clone())),
                Waiter::Creator(peer) => self.tell(
                    peer,
                    Notice::Companion {
                        session,
                        outcome: outcome.clone(),
                    },
                ),
            }
        }
        for (peer, id, request) in op.held {
            if let Some(other) = self.lifecycle((peer, id), request).await {
                debug_assert!(false, "{other:?} is not the lifecycle's");
            }
        }
    }

    /// Holds `request` of `session` until its shell's operation settles;
    /// `false` if none is under way.
    pub(super) fn held_for_shell(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        request: &Request,
    ) -> bool {
        let Some(op) = self.companions.ops.get_mut(&session) else {
            return false;
        };
        op.held.push((peer, id, request.clone()));
        true
    }

    /// `session` is deleted, or was: its companions tagged in `stop` are stopped,
    /// the others kept as the user's own; then [`Reply::Deleted`].
    pub(super) fn delete_shells(
        &self,
        (peer, id): (u64, u32),
        session: SessionId,
        stop: Vec<String>,
    ) {
        let Some(shells) = self.companions.shells.clone() else {
            return self.reply(peer, id, Reply::Deleted(ShellCleanup::default()));
        };
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let cleanup = crate::shells::cleanup(&*shells, session, &stop).await;
            let unseen = cleanup.unseen.is_some();
            let _ = msgs.send(Msg::Replied {
                peer,
                id,
                reply: Reply::Deleted(cleanup),
            });
            // Companions that could not be looked at are looked at again,
            // with the tags the user was shown, for a while.
            if unseen {
                for wait in CLEANUP_AGAIN {
                    tokio::time::sleep(wait).await;
                    if crate::shells::cleanup(&*shells, session, &stop)
                        .await
                        .unseen
                        .is_none()
                    {
                        break;
                    }
                }
            }
        });
    }

    /// The shell side, for work done off the actor.
    pub(super) fn shells(&self) -> Option<Arc<dyn Shells>> {
        self.companions.shells.clone()
    }

    /// Sends `notice` to one client, wherever it is connected.
    pub(super) fn tell(&self, peer: u64, notice: Notice) {
        if let Some(conn) = self.peers.get(&peer) {
            conn.send(Control::Notice(notice));
        } else if let Some(local) = self.locals.conns.get(&peer) {
            let _ = local.send(Control::Notice(notice));
        }
    }
}

/// When a companion cleanup that could not look is tried again.
const CLEANUP_AGAIN: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(5),
    std::time::Duration::from_secs(30),
    std::time::Duration::from_secs(120),
];
