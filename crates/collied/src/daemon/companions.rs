//! Companion shells, as the actor decides them (round M, M6): one
//! operation per session at a time, which everyone asking meanwhile joins;
//! the runtime's part is [`crate::shells`], run off the actor. Deleting,
//! landing or discarding a session waits until its shell's operation has
//! settled, then goes on as asked.

use std::sync::Arc;

use core_schema::cleanup::KeptCleanup;
use core_schema::collab::WorkspaceMode;
use core_schema::control::{
    CleanupPhase, Control, Notice, Refusal, Refused, Reply, Request, ShellCleanup, ShellOutcome,
};
use core_schema::hex::hex;
use core_schema::ids::{SessionId, TermId, UnixMillis};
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
    /// Whether what the tries came to is kept.
    keep: Keep,
    /// Times keeping it failed in a row.
    keep_failed: usize,
    /// Clients to tell how it ended once it is kept.
    told: std::collections::BTreeSet<u64>,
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
            keep: Keep::Kept,
            keep_failed: 0,
            told: std::collections::BTreeSet::new(),
        }
    }

    /// Nothing under way, owed or unkept: it may be forgotten.
    fn idle(&self) -> bool {
        !self.trying
            && self.keep == Keep::Kept
            && !self.due
            && self.waiting.is_empty()
            && self.told.is_empty()
    }
}

/// Whether what a cleanup's tries came to is kept in `records.db`. Until
/// it is, nobody hears it and no try begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    Kept,
    /// Not kept yet.
    Unkept,
    /// Not kept, and keeping it again is due.
    Due,
}

/// What a deleted session's cleanup sends itself.
#[derive(Debug)]
pub(super) enum CleanupMsg {
    /// A try of seeing to its companions ended.
    Tried {
        session: SessionId,
        /// The companions it sees to, as kept before any was touched;
        /// `None` if they could not be.
        targets: Option<Vec<(TermId, String)>>,
        cleanup: ShellCleanup,
    },
    /// Its companions are to be seen to again, unasked.
    Again(SessionId),
    /// What came of them is to be kept again.
    Keep(SessionId),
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

    /// `session` was deleted already: what came of its companions, as it
    /// stands (nothing tried again); asked with other shells to stop than
    /// its delete named, refused, and one deleted elsewhere or never is no
    /// such session.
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
        self.look_up_shell_cleanup((peer, id), session);
    }

    /// A client asks what came of `session`'s companions, as it stands:
    /// nothing is tried. Still in progress, the client hears how it ends.
    pub(super) fn look_up_shell_cleanup(&mut self, (peer, id): (u64, u32), session: SessionId) {
        if let Err(why) = self.deleted_cleanup(session) {
            return self.reply(peer, id, Reply::Refused(why));
        }
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            return;
        };
        if cleanup.keep != Keep::Kept {
            // What it came to is heard once it is kept.
            cleanup.waiting.push((peer, id));
            return;
        }
        if cleanup.kept.done.phase == CleanupPhase::InProgress {
            cleanup.asked_by.insert(peer);
        }
        let done = cleanup.kept.done.clone();
        self.reply(peer, id, Reply::Deleted(done));
    }

    /// The person asks for `session`'s companions to be seen to again:
    /// only a deleted session's, as its delete named them. Given up on, the
    /// host tries again for a while as after its delete.
    pub(super) fn retry_shell_cleanup(&mut self, (peer, id): (u64, u32), session: SessionId) {
        if let Err(why) = self.deleted_cleanup(session) {
            return self.reply(peer, id, Reply::Refused(why));
        }
        if let Some(cleanup) = self.companions.cleanups.get_mut(&session)
            && cleanup.kept.done.phase == CleanupPhase::Exhausted
        {
            cleanup.again = 0;
        }
        self.clean_up((peer, id), session);
    }

    /// Whether `session` is a deleted one whose cleanup the host knows.
    fn deleted_cleanup(&self, session: SessionId) -> Result<(), Refusal> {
        if self.members.contains_key(&session) {
            return Err(Refusal::new(
                Refused::SessionLive,
                "it is not deleted: its shells are its own",
            ));
        }
        if !self.companions.cleanups.contains_key(&session) {
            return Err(Refusal::new(
                Refused::NoSuchSession,
                "no deletion of it is known here: nothing is to be done to its shells",
            ));
        }
        Ok(())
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
        if cleanup.keep != Keep::Kept {
            // What it came to is heard once it is kept.
            cleanup.waiting.push((peer, id));
            return;
        }
        let Some(shells) = shells.filter(|_| !cleanup.kept.settled()) else {
            // Settled, or no shell side to see to any: as it stands.
            let done = cleanup.kept.done.clone();
            return self.reply(peer, id, Reply::Deleted(done));
        };
        cleanup.asked_by.insert(peer);
        cleanup.waiting.push((peer, id));
        Self::try_cleanup(cleanup, &self.msgs, shells, &self.records, session);
    }

    /// The cleanups in progress as the host starts are taken up again; one
    /// given up on waits to be asked.
    pub(super) fn resume_cleanups(&mut self) {
        let Some(shells) = self.companions.shells.clone() else {
            return;
        };
        for (session, cleanup) in &mut self.companions.cleanups {
            if !cleanup.kept.settled() && cleanup.kept.done.phase != CleanupPhase::Exhausted {
                Self::try_cleanup(cleanup, &self.msgs, shells.clone(), &self.records, *session);
            }
        }
    }

    /// Begins a try of `cleanup`, unless one is under way or what the last
    /// came to is not kept yet.
    fn try_cleanup(
        cleanup: &mut Cleanup,
        msgs: &tokio::sync::mpsc::UnboundedSender<Msg>,
        shells: Arc<dyn Shells>,
        records: &Arc<store_sqlite::SqliteRecords>,
        session: SessionId,
    ) {
        if cleanup.keep != Keep::Kept || std::mem::replace(&mut cleanup.trying, true) {
            return;
        }
        let (kept, msgs, records) = (cleanup.kept.clone(), msgs.clone(), records.clone());
        tokio::spawn(async move {
            let keep = move |kept: KeptCleanup| -> crate::shells::Boxed<Result<(), String>> {
                Box::pin(async move { records.put_cleanup(kept).await.map_err(|e| e.to_string()) })
            };
            let (targets, cleanup) = crate::shells::cleanup(&*shells, kept, keep).await;
            let _ = msgs.send(Msg::Cleanup(CleanupMsg::Tried {
                session,
                targets,
                cleanup,
            }));
        });
    }

    /// A try of `session`'s cleanup ended, adding to what came before: it
    /// is kept, then those waiting are answered; not all seen to, it is
    /// tried again unasked for a while, and every client that asked hears
    /// how it ends at last, whoever's try ended it.
    pub(super) async fn cleaned_up(
        &mut self,
        session: SessionId,
        targets: Option<Vec<(TermId, String)>>,
        done: ShellCleanup,
    ) {
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            return;
        };
        cleanup.trying = false;
        if targets.is_some() {
            cleanup.kept.targets = targets;
        }
        let left = cleanup.again < CLEANUP_AGAIN.len();
        cleanup
            .kept
            .add(done, UnixMillis(super::front::now_ms()), left);
        let settled = cleanup.kept.settled();
        let more = !settled && left;
        if !more {
            // At its end: a try due no longer is, and all who asked hear it.
            cleanup.due = false;
            let asked = std::mem::take(&mut cleanup.asked_by);
            cleanup.told.extend(asked);
        }
        if more && !cleanup.due {
            cleanup.due = true;
            let wait = CLEANUP_AGAIN[cleanup.again];
            cleanup.again += 1;
            let msgs = self.msgs.clone();
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let _ = msgs.send(Msg::Cleanup(CleanupMsg::Again(session)));
            });
        }
        if !settled && (!cleanup.waiting.is_empty() || !cleanup.told.is_empty()) {
            log(&format!(
                "after deleting {}, its shells are not all seen to: {:?}",
                hex(&session.0),
                cleanup.kept.done
            ));
        }
        cleanup.keep = Keep::Unkept;
        self.keep_cleanup(session).await;
    }

    /// Keeps what `session`'s cleanup came to, then answers those waiting
    /// and tells those owed it: nobody hears what is not kept. Failing, it
    /// is kept again later, the answers held until then.
    pub(super) async fn keep_cleanup(&mut self, session: SessionId) {
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            return;
        };
        if cleanup.keep == Keep::Kept {
            return;
        }
        let kept = cleanup.kept.clone();
        let result = self.records.put_cleanup(kept).await;
        let Some(cleanup) = self.companions.cleanups.get_mut(&session) else {
            return;
        };
        if let Err(e) = result {
            log(&format!(
                "what came of {}'s shells could not be kept, kept again later: {e}",
                hex(&session.0)
            ));
            let wait = KEEP_AGAIN[cleanup.keep_failed.min(KEEP_AGAIN.len() - 1)];
            cleanup.keep_failed += 1;
            if cleanup.keep != Keep::Due {
                cleanup.keep = Keep::Due;
                let msgs = self.msgs.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    let _ = msgs.send(Msg::Cleanup(CleanupMsg::Keep(session)));
                });
            }
            return;
        }
        cleanup.keep = Keep::Kept;
        cleanup.keep_failed = 0;
        let shown = cleanup.kept.done.clone();
        let waiting = std::mem::take(&mut cleanup.waiting);
        let answered: Vec<u64> = waiting.iter().map(|(peer, _)| *peer).collect();
        let told: Vec<u64> = std::mem::take(&mut cleanup.told)
            .into_iter()
            .filter(|peer| !answered.contains(peer))
            .collect();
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

    /// Forgets the cleanups settled longer ago than `kept_for`, from
    /// `records.db` first; one not idle, or that cannot be forgotten
    /// there, stays.
    pub(super) async fn prune_cleanups(&mut self, now: UnixMillis, kept_for: std::time::Duration) {
        let old: Vec<SessionId> = self
            .companions
            .cleanups
            .iter()
            .filter(|(_, c)| {
                c.idle() && c.kept.settled() && settled_long_ago(&c.kept, now, kept_for)
            })
            .map(|(s, _)| *s)
            .collect();
        for session in old {
            match self.records.remove_cleanup(session).await {
                Ok(()) => {
                    self.companions.cleanups.remove(&session);
                }
                Err(e) => log(&format!(
                    "a cleanup of {} settled long ago stays until the next try: {e}",
                    hex(&session.0)
                )),
            }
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
        Self::try_cleanup(cleanup, &self.msgs, shells, &self.records, session);
    }

    /// What a deleted session's cleanup sent itself.
    pub(super) async fn cleanup_msg(&mut self, msg: CleanupMsg) {
        match msg {
            CleanupMsg::Tried {
                session,
                targets,
                cleanup,
            } => self.cleaned_up(session, targets, cleanup).await,
            CleanupMsg::Again(session) => self.clean_up_again(session),
            CleanupMsg::Keep(session) => {
                // The retry due is this one: failing, another is.
                if let Some(cleanup) = self.companions.cleanups.get_mut(&session)
                    && cleanup.keep == Keep::Due
                {
                    cleanup.keep = Keep::Unkept;
                }
                self.keep_cleanup(session).await;
            }
        }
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

/// Whether `kept` settled longer ago than `kept_for`, by `now`.
pub(super) fn settled_long_ago(
    kept: &KeptCleanup,
    now: UnixMillis,
    kept_for: std::time::Duration,
) -> bool {
    kept.settled_at
        .is_some_and(|at| u128::from(now.0.saturating_sub(at.0)) > kept_for.as_millis())
}

/// When keeping what a cleanup came to is tried again, after each failure
/// in a row; the last again and again.
const KEEP_AGAIN: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(1),
    std::time::Duration::from_secs(5),
    std::time::Duration::from_secs(30),
];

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
    use core_schema::control::{
        CleanupPhase, Control, Notice, Refused, Reply, ShellCleanup, ShellOutcome,
    };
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
            Msg::Cleanup(msg) => daemon.cleanup_msg(msg).await,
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
        assert_eq!(first.phase, CleanupPhase::InProgress);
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
        assert_eq!(cleanup.phase, CleanupPhase::Exhausted, "given up on");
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

    /// A cleanup given up on stays so across a restart, tried only when the
    /// person asks again; looked up, it is said as it stands, nothing
    /// tried, and one looked up while in progress hears how it ends.
    #[tokio::test(start_paused = true)]
    async fn a_cleanup_given_up_on_waits_to_be_asked_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let shells = Arc::new(Scripted::default());
        *shells.lists.lock().unwrap() = (0..4)
            .map(|_| Err("the terminals did not answer".to_owned()))
            .collect();
        let mut first = daemon(&root, &shells).await;
        let (a, mut heard_a) = tokio::sync::mpsc::unbounded_channel();
        let (b, mut heard_b) = tokio::sync::mpsc::unbounded_channel();
        first.locals.conns.insert(7, a);
        first.locals.conns.insert(8, b);
        first.delete_shells((7, 1), asked(&["a"]));
        step(&mut first).await;
        let Reply::Deleted(tried) = answer(&mut heard_a, 1).await else {
            panic!("not deleted");
        };
        assert_eq!(tried.phase, CleanupPhase::InProgress);
        // Another looks it up: as it stands, nothing tried for it.
        first.look_up_shell_cleanup((8, 1), S);
        assert_eq!(answer(&mut heard_b, 1).await, Reply::Deleted(tried));
        assert_eq!(shells.lists.lock().unwrap().len(), 3, "a lookup tried");
        for _ in 0..3 {
            step(&mut first).await;
            step(&mut first).await;
        }
        for heard in [&mut heard_a, &mut heard_b] {
            let Some(Control::Notice(Notice::ShellCleanup { cleanup, .. })) =
                heard_within(heard).await
            else {
                panic!("not told how it ended");
            };
            assert_eq!(cleanup.phase, CleanupPhase::Exhausted);
        }
        drop(first);

        let again = Arc::new(Scripted::default());
        *again.lists.lock().unwrap() = VecDeque::from([Ok(vec![(TermId(1), "a".to_owned())])]);
        let mut daemon = daemon(&root, &again).await;
        let (client, mut heard) = tokio::sync::mpsc::unbounded_channel();
        daemon.locals.conns.insert(9, client);
        daemon.resume_cleanups();
        assert!(
            tokio::time::timeout(Duration::from_secs(60), daemon.inbox.recv())
                .await
                .is_err(),
            "tried unasked once given up on"
        );
        // A delete asked again (its answer lost) is answered as it stands.
        daemon.delete_shells_again((9, 0), S, &[]);
        let Reply::Deleted(again_asked) = answer(&mut heard, 0).await else {
            panic!("not answered");
        };
        assert_eq!(again_asked.phase, CleanupPhase::Exhausted);
        daemon.look_up_shell_cleanup((9, 1), S);
        let Reply::Deleted(looked) = answer(&mut heard, 1).await else {
            panic!("not answered");
        };
        assert_eq!(looked.phase, CleanupPhase::Exhausted, "given up on still");
        assert_eq!(again.lists.lock().unwrap().len(), 1, "a lookup tried");
        // The person asks again: tried, and seen to.
        daemon.retry_shell_cleanup((9, 2), S);
        step(&mut daemon).await;
        let Reply::Deleted(done) = answer(&mut heard, 2).await else {
            panic!("not answered");
        };
        assert_eq!(done.phase, CleanupPhase::Settled);
        assert_eq!(done.stopped, [TermId(1)]);
    }

    /// What a try came to is heard only once it is kept: a failure to keep
    /// it holds every answer, asked before or since, and it is kept again
    /// until it is.
    #[tokio::test(start_paused = true)]
    async fn nobody_hears_a_cleanup_not_kept_and_it_is_kept_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let shells = Arc::new(Scripted::default());
        let a = TermId(1);
        *shells.lists.lock().unwrap() = VecDeque::from([Ok(vec![(a, "a".to_owned())])]);
        let mut daemon = daemon(&root, &shells).await;
        let (client, mut heard) = tokio::sync::mpsc::unbounded_channel();
        daemon.locals.conns.insert(7, client);

        daemon.delete_shells((7, 1), asked(&["a"]));
        // The try kept its target and stopped it; then records.db fails.
        let tried = daemon.inbox.recv().await.unwrap();
        let raw = rusqlite::Connection::open(root.join("records.db")).unwrap();
        raw.execute_batch("ALTER TABLE cleanups RENAME TO away")
            .unwrap();
        let Msg::Cleanup(tried) = tried else {
            panic!("not the cleanup's");
        };
        daemon.cleanup_msg(tried).await;
        assert!(heard.try_recv().is_err(), "heard before it was kept");
        // Asked again meanwhile: held too, and no try begins.
        daemon.retry_shell_cleanup((7, 2), S);
        assert!(heard.try_recv().is_err());
        assert_eq!(shells.stopped.lock().unwrap().len(), 1, "tried once");
        // records.db works again: the retry keeps it, and both hear it.
        raw.execute_batch("ALTER TABLE away RENAME TO cleanups")
            .unwrap();
        step(&mut daemon).await;
        let done = ShellCleanup {
            stopped: vec![a],
            ..ShellCleanup::default()
        };
        assert_eq!(answer(&mut heard, 1).await, Reply::Deleted(done.clone()));
        assert_eq!(answer(&mut heard, 2).await, Reply::Deleted(done.clone()));
        let kept = daemon.records.cleanups().await.unwrap();
        assert_eq!(kept[0].done, done, "kept as it was heard");
    }

    /// A cleanup is kept a while from when it settled, not from when it
    /// was asked: one asked a month ago and settled now outlives a restart;
    /// one settled past the while goes, at the start or on the hourly
    /// prune, from records.db first.
    #[tokio::test(start_paused = true)]
    async fn a_cleanup_is_kept_a_while_from_when_it_settled() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        let shells = Arc::new(Scripted::default());
        let mut daemon = daemon(&root, &shells).await;
        let day = 24 * 3_600_000;
        let now = UnixMillis(super::super::front::now_ms());
        let settled = |session: SessionId, at: u64| {
            let mut kept = KeptCleanup::asked(session, Vec::new(), UnixMillis(now.0 - 40 * day));
            kept.add(ShellCleanup::default(), UnixMillis(at), true);
            kept
        };
        let (fresh, old) = (SessionId([6; 16]), SessionId([7; 16]));
        for kept in [settled(fresh, now.0 - day), settled(old, now.0 - 31 * day)] {
            daemon.records.put_cleanup(kept.clone()).await.unwrap();
            daemon
                .companions
                .cleanups
                .insert(kept.session, super::Cleanup::new(kept));
        }
        let month = Duration::from_hours(30 * 24);
        daemon.prune_cleanups(now, month).await;
        assert_eq!(
            daemon
                .companions
                .cleanups
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [fresh]
        );
        let kept: Vec<SessionId> = daemon
            .records
            .cleanups()
            .await
            .unwrap()
            .iter()
            .map(|k| k.session)
            .collect();
        assert_eq!(kept, [fresh]);
        // At the start too: settled a day ago, asked forty, it stays.
        let recovered = super::super::recovered_cleanups(&daemon.records, |_| false)
            .await
            .unwrap();
        assert_eq!(recovered.len(), 1);
    }
}
