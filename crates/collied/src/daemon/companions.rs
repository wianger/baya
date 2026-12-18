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

/// A deleted session's companions being seen to, until all are: one try
/// at a time, asked or tried again unasked, always with the shells to
/// stop its delete named.
#[derive(Debug, Default)]
pub(super) struct Cleanup {
    /// The tags of those to stop, as the user was shown them.
    stop: Vec<String>,
    /// The clients that asked: told how tries made unasked end.
    asked_by: std::collections::BTreeSet<u64>,
    /// A try is under way.
    trying: bool,
    /// Requests answered when the try under way ends.
    waiting: Vec<(u64, u32)>,
    /// Tries made unasked so far.
    again: usize,
    /// One unasked is due.
    due: bool,
}

/// The shell side of the daemon: the runtime's part, and what is under way.
#[derive(Default)]
pub(super) struct Companions {
    shells: Option<Arc<dyn Shells>>,
    ops: std::collections::BTreeMap<SessionId, ShellOp>,
    cleanups: std::collections::BTreeMap<SessionId, Cleanup>,
    next: u64,
}

impl std::fmt::Debug for Companions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Companions")
            .field("shells", &self.shells.is_some())
            .field("ops", &self.ops)
            .field("cleanups", &self.cleanups)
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

    /// `session` is deleted: its companions tagged in `stop` are stopped,
    /// the others kept as the user's own; then [`Reply::Deleted`].
    pub(super) fn delete_shells(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        stop: Vec<String>,
    ) {
        // Asked anew: what was asked before gives way.
        let cleanup = Cleanup {
            stop,
            ..Cleanup::default()
        };
        self.companions.cleanups.insert(session, cleanup);
        self.clean_up((peer, id), session);
    }

    /// `session` was deleted already: its companions are seen to again,
    /// with the shells its delete named; asked with others, refused.
    pub(super) fn delete_shells_again(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        stop: &[String],
    ) {
        let named = self
            .companions
            .cleanups
            .get(&session)
            .map_or(&[][..], |c| &c.stop[..]);
        if !stop.is_empty() && stop != named {
            return self.reply(
                peer,
                id,
                Reply::Refused(Refusal::new(
                    Refused::NoSuchSession,
                    "it is deleted already: its shells are seen to only as its delete named them",
                )),
            );
        }
        self.clean_up((peer, id), session);
    }

    /// A client asks for `session`'s companions to be seen to again.
    pub(super) fn retry_shell_cleanup(&mut self, (peer, id): (u64, u32), session: SessionId) {
        if self.members.contains_key(&session) {
            return self.reply(
                peer,
                id,
                Reply::Refused(Refusal::new(
                    Refused::SessionLive,
                    "it is not deleted: its shells are its own",
                )),
            );
        }
        self.clean_up((peer, id), session);
    }

    /// Tries `session`'s cleanup, `(peer, id)` answered as it ends: at
    /// once, or after the try under way.
    fn clean_up(&mut self, (peer, id): (u64, u32), session: SessionId) {
        let Some(shells) = self.companions.shells.clone() else {
            return self.reply(peer, id, Reply::Deleted(ShellCleanup::default()));
        };
        let cleanup = self.companions.cleanups.entry(session).or_default();
        cleanup.asked_by.insert(peer);
        cleanup.waiting.push((peer, id));
        Self::try_cleanup(cleanup, &self.msgs, shells, session);
    }

    /// Begins a try of `cleanup`, unless one is under way.
    fn try_cleanup(
        cleanup: &mut Cleanup,
        msgs: &tokio::sync::mpsc::UnboundedSender<Msg>,
        shells: Arc<dyn Shells>,
        session: SessionId,
    ) {
        if std::mem::replace(&mut cleanup.trying, true) {
            return;
        }
        let (stop, msgs) = (cleanup.stop.clone(), msgs.clone());
        tokio::spawn(async move {
            let cleanup = crate::shells::cleanup(&*shells, session, &stop).await;
            let _ = msgs.send(Msg::CleanedUp { session, cleanup });
        });
    }

    /// A try of `session`'s cleanup ended: those waiting are answered; not
    /// all seen to, it is tried again unasked for a while, and those who
    /// asked hear how it ends at last.
    pub(super) fn cleaned_up(&mut self, session: SessionId, done: &ShellCleanup) {
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            return;
        };
        cleanup.trying = false;
        let waiting = std::mem::take(&mut cleanup.waiting);
        let answered: Vec<u64> = waiting.iter().map(|(peer, _)| *peer).collect();
        let more = !done.settled() && cleanup.again < CLEANUP_AGAIN.len();
        let told: Vec<u64> = if more || cleanup.due {
            Vec::new()
        } else {
            cleanup
                .asked_by
                .iter()
                .filter(|peer| !answered.contains(peer))
                .copied()
                .collect()
        };
        if more && !cleanup.due {
            cleanup.due = true;
            let wait = CLEANUP_AGAIN[cleanup.again];
            cleanup.again += 1;
            let msgs = self.msgs.clone();
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let _ = msgs.send(Msg::CleanUpAgain(session));
            });
        }
        if done.settled() {
            self.companions.cleanups.remove(&session);
        } else if !answered.is_empty() || !told.is_empty() {
            log(&format!(
                "after deleting {}, its shells are not all seen to: {done:?}",
                hex(&session.0)
            ));
        }
        for (peer, id) in waiting {
            self.reply(peer, id, Reply::Deleted(done.clone()));
        }
        for peer in told {
            self.tell(
                peer,
                Notice::ShellCleanup {
                    session,
                    cleanup: done.clone(),
                },
            );
        }
    }

    /// The time came to try `session`'s cleanup again, unasked.
    pub(super) fn clean_up_again(&mut self, session: SessionId) {
        let Some(shells) = self.companions.shells.clone() else {
            return;
        };
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            return;
        };
        cleanup.due = false;
        Self::try_cleanup(cleanup, &self.msgs, shells, session);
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use core_schema::control::{Control, Notice, Refused, Reply, ShellCleanup, ShellOutcome};
    use core_schema::ids::{DeviceId, SessionId, TermId};

    use super::super::{Daemon, Msg, Settings, open};
    use super::Companions;
    use crate::shells::{Boxed, Provide, Shells};

    const S: SessionId = SessionId([4; 16]);

    /// A listing of companions, or why there is none.
    type Listed = Result<Vec<(TermId, String)>, String>;

    /// Shells answering as told: listings, then stops, each in turn;
    /// past the script, nothing listed and every stop done.
    #[derive(Default)]
    struct Scripted {
        lists: Mutex<VecDeque<Listed>>,
        stops: Mutex<VecDeque<Result<(), String>>>,
        /// The tags each stop was asked with.
        stopped: Mutex<Vec<String>>,
    }

    impl Shells for Scripted {
        fn provide(&self, _: Provide) -> Boxed<ShellOutcome> {
            Box::pin(async { ShellOutcome::Failed("not asked".to_owned()) })
        }
        fn companions(&self, _: SessionId) -> Boxed<Result<Vec<(TermId, String)>, String>> {
            let listed = self
                .lists
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(Vec::new()));
            Box::pin(async move { listed })
        }
        fn stop(&self, _: TermId, tag: String) -> Boxed<Result<(), String>> {
            self.stopped.lock().unwrap().push(tag);
            let done = self.stops.lock().unwrap().pop_front().unwrap_or(Ok(()));
            Box::pin(async move { done })
        }
        fn release(&self, _: TermId, _: String) -> Boxed<Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// The next thing the cleanup sends itself, handled as the loop would.
    async fn step(daemon: &mut Daemon<testkit::MemWorkerIpc>) {
        match daemon.inbox.recv().await.unwrap() {
            Msg::CleanedUp { session, cleanup } => daemon.cleaned_up(session, &cleanup),
            Msg::CleanUpAgain(session) => daemon.clean_up_again(session),
            _ => panic!("not the cleanup's"),
        }
    }

    /// A cleanup that cannot look, then cannot stop a shell, is tried again
    /// unasked and, failing still, said to whoever asked; asked again, it
    /// stops only the shells its delete named.
    #[tokio::test(start_paused = true)]
    async fn a_cleanup_not_all_done_is_said_and_tried_again_as_it_was_asked() {
        let dir = tempfile::tempdir().unwrap();
        let (reports, _r) = tokio::sync::mpsc::unbounded_channel();
        let settings = Settings {
            host: DeviceId::from_static("d1"),
            root: dir.path().join("data"),
            scan_every: Duration::from_secs(3600),
            worker: PathBuf::from("acp-worker"),
            launch_timeout: Duration::from_secs(1),
        };
        let mut daemon = open(testkit::MemWorkerIpc::default(), settings, reports)
            .await
            .unwrap();
        let shells = Arc::new(Scripted::default());
        let (a, b) = (TermId(1), TermId(2));
        *shells.lists.lock().unwrap() = VecDeque::from([
            Err("the terminals did not answer".to_owned()),
            Ok(vec![(a, "a".to_owned()), (b, "b".to_owned())]),
            Ok(vec![(a, "a".to_owned())]),
            Ok(vec![(a, "a".to_owned())]),
            Ok(vec![(a, "a".to_owned())]),
        ]);
        *shells.stops.lock().unwrap() = (0..3)
            .map(|_| Err("it would not exit".to_owned()))
            .collect();
        daemon.companions = Companions::with(shells.clone());
        let (client, mut heard) = tokio::sync::mpsc::unbounded_channel();
        daemon.locals.conns.insert(7, client);

        daemon.delete_shells((7, 1), S, vec!["a".to_owned()]);
        step(&mut daemon).await;
        let Some(Control::Reply {
            id: 1,
            body: Reply::Deleted(first),
        }) = heard.recv().await
        else {
            panic!("no answer");
        };
        assert!(first.unseen.is_some());
        // Tried again unasked: it looks, keeps b, cannot stop a, three times.
        for _ in 0..3 {
            step(&mut daemon).await;
            step(&mut daemon).await;
        }
        let Some(Control::Notice(Notice::ShellCleanup { session, cleanup })) = heard.recv().await
        else {
            panic!("not said");
        };
        assert_eq!(session, S);
        assert_eq!(cleanup.failed, [(a, "it would not exit".to_owned())]);
        assert!(heard.try_recv().is_err(), "said once, at the end");

        // Asked again, the session long deleted: as its delete named them.
        *shells.lists.lock().unwrap() = VecDeque::from([Ok(vec![(a, "a".to_owned())])]);
        daemon.retry_shell_cleanup((7, 2), S);
        step(&mut daemon).await;
        let Some(Control::Reply {
            id: 2,
            body: Reply::Deleted(done),
        }) = heard.recv().await
        else {
            panic!("no answer");
        };
        assert_eq!(
            done,
            ShellCleanup {
                stopped: vec![a],
                ..ShellCleanup::default()
            }
        );
        assert!(shells.stopped.lock().unwrap().iter().all(|tag| tag == "a"));

        // A delete asked again naming other shells to stop is refused.
        daemon.delete_shells_again((7, 3), S, &["b".to_owned()]);
        let Some(Control::Reply {
            id: 3,
            body: Reply::Refused(refused),
        }) = heard.recv().await
        else {
            panic!("not refused");
        };
        assert_eq!(refused.why, Refused::NoSuchSession);
    }
}
