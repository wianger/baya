//! Companion shells, as the actor decides them (round M, M6): one
//! operation per session at a time, which everyone asking meanwhile joins;
//! the runtime's part is [`crate::shells`], run off the actor. Deleting,
//! landing or discarding a session waits until its shell's operation has
//! settled, then goes on as asked.

use std::sync::Arc;

use core_schema::cleanup::KeptCleanup;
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
/// stop its delete named. Known from its delete on, settled or not, as
/// `records.db` keeps it.
#[derive(Debug)]
pub(super) struct Cleanup {
    /// As kept: the tags of those to stop, as the user was shown them, and
    /// what every try came to.
    kept: KeptCleanup,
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

impl Cleanup {
    fn new(kept: KeptCleanup) -> Self {
        Self {
            kept,
            asked_by: std::collections::BTreeSet::new(),
            trying: false,
            waiting: Vec::new(),
            again: 0,
            due: false,
        }
    }
}

impl Companions {
    /// No shell side yet, the cleanups `records.db` kept known.
    pub(super) fn recovered(kept: Vec<KeptCleanup>) -> Self {
        Self {
            cleanups: kept
                .into_iter()
                .map(|k| (k.session, Cleanup::new(k)))
                .collect(),
            ..Self::default()
        }
    }

    /// Companion shells made through `shells`.
    pub(super) fn attach(&mut self, shells: Arc<dyn Shells>) {
        self.shells = Some(shells);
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

    /// `session` is deleted, `kept` written before it was: its companions
    /// tagged in its stop are stopped, the others kept as the user's own;
    /// then [`Reply::Deleted`].
    pub(super) fn delete_shells(&mut self, (peer, id): (u64, u32), kept: KeptCleanup) {
        let session = kept.session;
        self.companions.cleanups.insert(session, Cleanup::new(kept));
        self.clean_up((peer, id), session);
    }

    /// `session` was deleted already: its companions are seen to again,
    /// with the shells its delete named; asked with others, refused, and
    /// one deleted elsewhere or never is no such session.
    pub(super) fn delete_shells_again(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        stop: &[String],
    ) {
        let Some(cleanup) = self.companions.cleanups.get(&session) else {
            return self.reply(
                peer,
                id,
                Reply::Refused(Refusal::new(Refused::NoSuchSession, "no such session")),
            );
        };
        if !stop.is_empty() && stop != cleanup.kept.stop {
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

    /// A client asks for `session`'s companions to be seen to again, or
    /// what came of them: only a deleted session's, as its delete named
    /// them.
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
        if !self.companions.cleanups.contains_key(&session) {
            return self.reply(
                peer,
                id,
                Reply::Refused(Refusal::new(
                    Refused::NoSuchSession,
                    "no deletion of it is known here: nothing is to be done to its shells",
                )),
            );
        }
        self.clean_up((peer, id), session);
    }

    /// Answers `(peer, id)` with what came of `session`'s cleanup, every
    /// try's together: at once once settled, else as the try under way,
    /// or one begun now, ends.
    fn clean_up(&mut self, (peer, id): (u64, u32), session: SessionId) {
        let shells = self.companions.shells.clone();
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            debug_assert!(false, "a cleanup asked for is known");
            return;
        };
        let Some(shells) = shells.filter(|_| !cleanup.kept.settled()) else {
            // Settled, or no shell side to see to any: as it stands.
            let done = cleanup.kept.done.clone();
            return self.reply(peer, id, Reply::Deleted(done));
        };
        cleanup.asked_by.insert(peer);
        cleanup.waiting.push((peer, id));
        Self::try_cleanup(cleanup, &self.msgs, shells, session);
    }

    /// The cleanups not settled as the host starts are taken up again.
    pub(super) fn resume_cleanups(&mut self) {
        let Some(shells) = self.companions.shells.clone() else {
            return;
        };
        for (session, cleanup) in &mut self.companions.cleanups {
            if !cleanup.kept.settled() {
                Self::try_cleanup(cleanup, &self.msgs, shells.clone(), *session);
            }
        }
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
        let (stop, msgs) = (cleanup.kept.stop.clone(), msgs.clone());
        tokio::spawn(async move {
            let cleanup = crate::shells::cleanup(&*shells, session, &stop).await;
            let _ = msgs.send(Msg::CleanedUp { session, cleanup });
        });
    }

    /// A try of `session`'s cleanup ended, adding to what came before: it
    /// is kept, then those waiting are answered; not all seen to, it is
    /// tried again unasked for a while, and every client that asked hears
    /// how it ends at last, whoever's try ended it.
    pub(super) async fn cleaned_up(&mut self, session: SessionId, done: ShellCleanup) {
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            return;
        };
        cleanup.trying = false;
        cleanup.kept.add(done);
        let kept = cleanup.kept.clone();
        let settled = kept.settled();
        let waiting = std::mem::take(&mut cleanup.waiting);
        let answered: Vec<u64> = waiting.iter().map(|(peer, _)| *peer).collect();
        let more = !settled && cleanup.again < CLEANUP_AGAIN.len();
        let told: Vec<u64> = if more {
            Vec::new()
        } else {
            // At its end: a try due no longer is.
            cleanup.due = false;
            std::mem::take(&mut cleanup.asked_by)
                .into_iter()
                .filter(|peer| !answered.contains(peer))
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
        if !settled && (!answered.is_empty() || !told.is_empty()) {
            log(&format!(
                "after deleting {}, its shells are not all seen to: {:?}",
                hex(&session.0),
                kept.done
            ));
        }
        let shown = kept.done.clone();
        // Kept before anyone hears it: a host stopping now still knows.
        if let Err(e) = self.records.put_cleanup(kept).await {
            log(&format!(
                "what came of {}'s shells could not be kept: {e}",
                hex(&session.0)
            ));
        }
        for (peer, id) in waiting {
            self.reply(peer, id, Reply::Deleted(shown.clone()));
        }
        for peer in told {
            self.tell(
                peer,
                Notice::ShellCleanup {
                    session,
                    cleanup: shown.clone(),
                },
            );
        }
    }

    /// The time came to try `session`'s cleanup again, unasked: not if it
    /// settled meanwhile.
    pub(super) fn clean_up_again(&mut self, session: SessionId) {
        let Some(shells) = self.companions.shells.clone() else {
            return;
        };
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            return;
        };
        if !std::mem::replace(&mut cleanup.due, false) || cleanup.kept.settled() {
            return;
        }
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

    use core_schema::cleanup::KeptCleanup;
    use core_schema::control::{Control, Notice, Refused, Reply, ShellCleanup, ShellOutcome};
    use core_schema::ids::{DeviceId, SessionId, TermId, UnixMillis};

    use super::super::{Daemon, Msg, Settings, open};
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
            Msg::CleanedUp { session, cleanup } => daemon.cleaned_up(session, cleanup).await,
            Msg::CleanUpAgain(session) => daemon.clean_up_again(session),
            _ => panic!("not the cleanup's"),
        }
    }

    /// A cleanup that cannot look, then cannot stop a shell, is tried again
    /// unasked and, failing still, said to whoever asked; asked again, it
    /// stops only the shells its delete named.
    /// A daemon on `root`, its shells as scripted.
    async fn daemon(
        root: &std::path::Path,
        shells: &Arc<Scripted>,
    ) -> Daemon<testkit::MemWorkerIpc> {
        let (reports, _r) = tokio::sync::mpsc::unbounded_channel();
        let settings = Settings {
            host: DeviceId::from_static("d1"),
            root: root.to_owned(),
            scan_every: Duration::from_secs(3600),
            worker: PathBuf::from("acp-worker"),
            launch_timeout: Duration::from_secs(1),
        };
        let mut daemon = open(testkit::MemWorkerIpc::default(), settings, reports)
            .await
            .unwrap();
        daemon.companions.attach(shells.clone());
        daemon
    }

    fn asked(stop: &[&str]) -> KeptCleanup {
        KeptCleanup::asked(
            S,
            stop.iter().map(|t| (*t).to_owned()).collect(),
            UnixMillis(0),
        )
    }

    /// The next thing `heard` was sent; `None` if nothing comes within the
    /// limit (on a paused clock, at once).
    async fn heard_within(
        heard: &mut tokio::sync::mpsc::UnboundedReceiver<Control>,
    ) -> Option<Control> {
        tokio::time::timeout(Duration::from_secs(10), heard.recv())
            .await
            .ok()
            .flatten()
    }

    /// What `heard` was answered to request `id`.
    async fn answer(heard: &mut tokio::sync::mpsc::UnboundedReceiver<Control>, id: u32) -> Reply {
        match heard_within(heard).await {
            Some(Control::Reply { id: got, body }) if got == id => body,
            other => panic!("not the answer to {id}: {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_cleanup_not_all_done_is_said_and_tried_again_as_it_was_asked() {
        let dir = tempfile::tempdir().unwrap();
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
        let mut daemon = daemon(&dir.path().join("data"), &shells).await;
        let (client, mut heard) = tokio::sync::mpsc::unbounded_channel();
        daemon.locals.conns.insert(7, client);

        daemon.delete_shells((7, 1), asked(&["a"]));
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
        assert_eq!(cleanup.kept, [b], "every try's together");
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
                kept: vec![b],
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

    /// Whoever's try ends a cleanup, every client that asked hears how it
    /// ended, a try due unasked or not; the try due then makes none.
    ///
    /// On the real clock: the try due (5 s on) stays due throughout.
    #[tokio::test]
    async fn a_cleanup_ended_by_another_is_said_to_all_who_asked() {
        let dir = tempfile::tempdir().unwrap();
        let shells = Arc::new(Scripted::default());
        *shells.lists.lock().unwrap() =
            VecDeque::from([Err("the terminals did not answer".to_owned())]);
        let mut daemon = daemon(&dir.path().join("data"), &shells).await;
        let (a, mut heard_a) = tokio::sync::mpsc::unbounded_channel();
        let (b, mut heard_b) = tokio::sync::mpsc::unbounded_channel();
        daemon.locals.conns.insert(7, a);
        daemon.locals.conns.insert(8, b);

        daemon.delete_shells((7, 1), asked(&["a"]));
        step(&mut daemon).await;
        let Reply::Deleted(first) = answer(&mut heard_a, 1).await else {
            panic!("not deleted");
        };
        assert!(first.unseen.is_some());
        assert!(daemon.companions.cleanups[&S].due);
        // Another client asks while a try is due unasked: it settles.
        daemon.retry_shell_cleanup((8, 1), S);
        step(&mut daemon).await;
        assert_eq!(
            answer(&mut heard_b, 1).await,
            Reply::Deleted(ShellCleanup::default())
        );
        let Some(Control::Notice(Notice::ShellCleanup { cleanup, .. })) =
            heard_within(&mut heard_a).await
        else {
            panic!("the first to ask never heard");
        };
        assert!(cleanup.settled());
        // The try that was due makes none.
        daemon.clean_up_again(S);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(daemon.inbox.try_recv().is_err(), "tried again once settled");
        assert_eq!(shells.lists.lock().unwrap().len(), 0);
    }

    /// A cleanup no delete asked for here is refused; a delete asked again
    /// once its cleanup settled answers what came of it, every try's
    /// together, trying nothing.
    #[tokio::test(start_paused = true)]
    async fn only_a_known_cleanup_is_answered() {
        let dir = tempfile::tempdir().unwrap();
        let shells = Arc::new(Scripted::default());
        *shells.lists.lock().unwrap() = VecDeque::from([Ok(vec![(TermId(1), "a".to_owned())])]);
        let mut daemon = daemon(&dir.path().join("data"), &shells).await;
        let (client, mut heard) = tokio::sync::mpsc::unbounded_channel();
        daemon.locals.conns.insert(7, client);

        daemon.retry_shell_cleanup((7, 1), S);
        let Reply::Refused(why) = answer(&mut heard, 1).await else {
            panic!("tried a cleanup no one asked for");
        };
        assert_eq!(why.why, Refused::NoSuchSession);
        daemon.delete_shells_again((7, 2), S, &[]);
        let Reply::Refused(why) = answer(&mut heard, 2).await else {
            panic!("tried a cleanup no one asked for");
        };
        assert_eq!(why.why, Refused::NoSuchSession);

        daemon.delete_shells((7, 3), asked(&["a"]));
        step(&mut daemon).await;
        let settled = answer(&mut heard, 3).await;
        assert_eq!(
            settled,
            Reply::Deleted(ShellCleanup {
                stopped: vec![TermId(1)],
                ..ShellCleanup::default()
            })
        );
        daemon.delete_shells_again((7, 4), S, &["a".to_owned()]);
        assert_eq!(answer(&mut heard, 4).await, settled);
        assert_eq!(shells.stopped.lock().unwrap().len(), 1, "tried once");
    }

    /// What a delete asked of its shells outlives the host: started again,
    /// it carries on with the shells to stop as they were named; one kept
    /// for a session still here was for a delete that never happened.
    #[tokio::test(start_paused = true)]
    async fn a_cleanup_is_taken_up_again_as_the_host_starts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let shells = Arc::new(Scripted::default());
        *shells.lists.lock().unwrap() =
            VecDeque::from([Err("the terminals did not answer".to_owned())]);
        let mut first = daemon(&root, &shells).await;
        first.records.put_cleanup(asked(&["a"])).await.unwrap();
        first.delete_shells((7, 1), asked(&["a"]));
        step(&mut first).await;
        // One kept for a session still here: its delete never happened.
        let still_here = SessionId([5; 16]);
        first
            .records
            .put_cleanup(KeptCleanup::asked(
                still_here,
                vec!["x".to_owned()],
                UnixMillis(0),
            ))
            .await
            .unwrap();
        let recovered = super::super::recovered_cleanups(&first.records, |s| s == still_here)
            .await
            .unwrap();
        assert_eq!(recovered.iter().map(|k| k.session).collect::<Vec<_>>(), [S]);
        drop(first);

        let again = Arc::new(Scripted::default());
        *again.lists.lock().unwrap() = VecDeque::from([Ok(vec![(TermId(1), "a".to_owned())])]);
        let mut daemon = daemon(&root, &again).await;
        assert_eq!(
            daemon
                .companions
                .cleanups
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [S]
        );
        daemon.resume_cleanups();
        step(&mut daemon).await;
        assert_eq!(
            *again.stopped.lock().unwrap(),
            ["a"],
            "as its delete named them"
        );
        let kept = daemon.records.cleanups().await.unwrap();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].settled());
    }
}
