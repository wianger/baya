//! Parallel runs: one prompt given to several agents at once, each member
//! a worktree session started from one commit.
//!
//! A run is kept before any member starts, with every member's session ID
//! chosen up front; each member's worktree is made one after another (the
//! repository's lock), and its worker launched while the next is made. The
//! clients hear each member's progress as [`Notice::Run`]. A host that
//! stops midway does not start the members it had not: they fail, so the
//! user's agents are never spent unasked.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::Instant;

use core_ports::EventStore as _;
use core_ports::{PortError, WorkerIpc};
use core_schema::collab::NoChanges;
use core_schema::collab::Workspace;
use core_schema::control::{Control, Notice, Refusal, Refused, Reply};
use core_schema::event::{EventKey, StateField, StateKey};
use core_schema::hex::hex;
use core_schema::ids::{PromptId, RunId, SessionId, UnixMillis};
use core_schema::prompt::Part;
use core_schema::run::{
    Compared, Diff, Excerpt, MAX_MEMBERS, Member, MemberSummary, NewRun, Run, RunMember,
    RunSummary, Stage,
};
use store_sqlite::{Access, KeptRun, SqliteEventStore, SqliteRunStore, StoreRoot};

use super::front::now_ms;
use super::{Daemon, Msg, Spawning, To, Where, log, random};
use crate::collab;
use crate::launch::{self, Launch};

/// A run the host keeps, and what only this process knows of it.
pub(super) struct Running {
    kept: KeptRun,
    /// Asked for it, waiting for it to be kept.
    waiting: Vec<(u64, u32)>,
    /// Kept in `runs.db`: the clients know of it.
    stored: bool,
    /// Its repository, while members are still to be made.
    repo: PathBuf,
    /// Where they start, until they are being made.
    from: Option<vcs::StartPoint>,
    /// The prompt, while members are still to start.
    prompt: Vec<Part>,
    /// Set by a cancel: the members not yet made are not.
    cancel: Arc<AtomicBool>,
}

/// A run whose base is being resolved: who asked, and with what.
pub(super) struct Resolving {
    fingerprint: [u8; 32],
    waiting: Vec<(u64, u32)>,
}

/// What a run's preparation or launch reports.
pub(super) enum RunEvent {
    /// Its base resolved, or not: the run can be kept.
    Resolved {
        new: NewRun,
        repo: PathBuf,
        result: Result<vcs::StartPoint, Refusal>,
    },
    /// Kept in `runs.db`, or not.
    Kept(Result<(), String>),
    /// A member's worktree is made, or could not be.
    Prepared {
        ordinal: u8,
        result: Result<Workspace, String>,
    },
    /// A member is done with as part of its run, what it left behind
    /// thrown away.
    Settled { ordinal: u8, stage: Stage },
    /// A change of the run was written to `runs.db` (the run as written),
    /// or could not be: clients are told only what is kept.
    Stored(Result<Run, String>),
    /// A started member's prompt was given, or not.
    Prompted {
        ordinal: u8,
        result: Result<(), String>,
    },
}

/// The fingerprint of a request, to tell it asked again from another.
fn fingerprint(new: &NewRun) -> [u8; 32] {
    *blake3::hash(&core_schema::codec::encode(new)).as_bytes()
}

/// Reads the runs kept at the last stop. A member under way then (waiting
/// or started) never goes on: if its session began, it is what its log
/// says, given its prompt if the log has that prompt, by its ID, and else
/// stopped before it was given; nothing is given again. One whose session
/// had not begun failed, and its worktree, if it got one, is thrown away.
/// A run whose members' sessions are all deleted is forgotten.
pub(super) async fn recover(
    root: &StoreRoot,
    store: &SqliteRunStore,
    exists: impl Fn(SessionId) -> bool,
) -> Result<BTreeMap<RunId, Running>, String> {
    let mut runs = BTreeMap::new();
    for mut kept in store.all().await.map_err(|e| e.to_string())? {
        let mut changed = false;
        for member in &mut kept.run.members {
            let has_log = root.session_path(member.session).exists();
            let prompt = kept.prompts.get(usize::from(member.ordinal)).copied();
            let why = match member.stage {
                Stage::Waiting | Stage::Started if !has_log => "the host stopped before it started",
                Stage::Waiting | Stage::Started => {
                    match prompted(root, member.session, prompt).await {
                        Ok(true) => {
                            member.stage = Stage::Prompted;
                            changed = true;
                            continue;
                        }
                        Ok(false) => "the host stopped before its prompt was given",
                        Err(_) => {
                            "the host stopped while its prompt was given; whether it was cannot be read"
                        }
                    }
                }
                _ => continue,
            };
            if !has_log {
                throw_away(root.path(), member.session);
            }
            member.stage = Stage::Failed {
                why: why.to_owned(),
                started: has_log,
            };
            changed = true;
        }
        if spent(&kept.run, &exists) {
            store
                .remove(kept.run.run)
                .await
                .map_err(|e| e.to_string())?;
            continue;
        }
        if changed {
            store.put(kept.clone()).await.map_err(|e| e.to_string())?;
        }
        runs.insert(
            kept.run.run,
            Running {
                kept,
                waiting: Vec::new(),
                stored: true,
                repo: PathBuf::new(),
                from: None,
                prompt: Vec::new(),
                cancel: Arc::new(AtomicBool::new(true)),
            },
        );
    }
    Ok(runs)
}

/// Whether `session`'s log has the prompt `id` (every prompt taken is
/// written there first, queued).
async fn prompted(
    root: &StoreRoot,
    session: SessionId,
    id: Option<PromptId>,
) -> Result<bool, String> {
    let Some(id) = id else {
        return Ok(false);
    };
    let store = SqliteEventStore::open(root, session, Access::Reader).map_err(|e| e.to_string())?;
    let found = store
        .entity(EventKey::Prompt(id))
        .await
        .map_err(|e| e.to_string())?;
    // Dropped, it was given too: the drop takes the prompt's place.
    Ok(found.is_some())
}

/// Whether a run has nothing left to show: settled, and every member
/// that had a session has had it deleted. One whose members all failed
/// before their sessions began is kept until the user forgets it.
fn spent(run: &Run, exists: impl Fn(SessionId) -> bool) -> bool {
    run.is_settled()
        && run.members.iter().any(|m| m.stage.has_session())
        && !run.members.iter().any(|m| exists(m.session))
}

/// Throws away a member's worktree that never got a session. Blocking.
fn throw_away(root: &Path, session: SessionId) {
    let dir = launch::worktree_dir(root, session);
    let own = launch::own_branch(session);
    // Nothing of a session's is on it: where it is now is what goes.
    let at = vcs::resolve(&dir, &format!("refs/heads/{own}")).ok();
    if dir.exists()
        && let Err(e) = vcs::discard_worktree(&dir, &own, at.as_deref(), || Ok(()))
    {
        log(&format!("throwing away {}: {e}", dir.display()));
    }
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    /// Every run the clients know of.
    pub(super) fn runs_known(&self) -> Vec<Run> {
        self.runs
            .values()
            .filter(|r| r.stored)
            .map(|r| r.kept.run.clone())
            .collect()
    }

    /// A client asks for a run.
    pub(super) fn create_run(&mut self, (peer, id): (u64, u32), new: NewRun) {
        if let Err(why) = self.ask_run((peer, id), new) {
            self.reply(peer, id, Reply::Refused(why));
        }
    }

    fn ask_run(&mut self, (peer, id): (u64, u32), new: NewRun) -> Result<(), Refusal> {
        let fingerprint = fingerprint(&new);
        let differs = || {
            Refusal::new(
                Refused::RunDiffers,
                "a run with this ID was asked for with other parameters",
            )
        };
        if let Some(running) = self.runs.get_mut(&new.run) {
            if running.kept.fingerprint != fingerprint {
                return Err(differs());
            }
            if running.stored {
                let reply = Reply::Run(running.kept.run.clone());
                self.reply(peer, id, reply);
            } else {
                running.waiting.push((peer, id));
            }
            return Ok(());
        }
        if let Some(resolving) = self.resolving.get_mut(&new.run) {
            if resolving.fingerprint != fingerprint {
                return Err(differs());
            }
            resolving.waiting.push((peer, id));
            return Ok(());
        }
        let members: usize = new.agents.iter().map(|a| usize::from(a.count)).sum();
        if members == 0 || members > MAX_MEMBERS || new.agents.iter().any(|a| a.count == 0) {
            return Err(Refusal::new(
                Refused::RunSize,
                format!("a run has 1 to {MAX_MEMBERS} members, each agent at least one"),
            ));
        }
        for agent in &new.agents {
            self.agent_command(&agent.agent)?;
        }
        let repo = self.config.repo(&new.repo).ok_or_else(|| {
            Refusal::new(
                Refused::NoSuchRepository {
                    repo: new.repo.clone(),
                },
                format!(
                    "no repository {}: not an alias here, nor an absolute path",
                    new.repo
                ),
            )
        })?;
        self.resolving.insert(
            new.run,
            Resolving {
                fingerprint,
                waiting: vec![(peer, id)],
            },
        );
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let (dir, base) = (repo.clone(), new.base.clone());
            let result = tokio::task::spawn_blocking(move || resolve(&dir, base.as_deref()))
                .await
                .unwrap_or_else(|e| Err(Refusal::other(e.to_string())));
            let run = new.run;
            let event = RunEvent::Resolved { new, repo, result };
            let _ = msgs.send(Msg::Run(run, Box::new(event)));
        });
        Ok(())
    }

    /// What happened to one of the runs.
    pub(super) fn run_event(&mut self, run: RunId, event: RunEvent) {
        match event {
            RunEvent::Resolved { new, repo, result } => self.resolved(new, repo, result),
            RunEvent::Kept(result) => self.kept(run, result),
            RunEvent::Prepared { ordinal, result } => self.prepared(run, ordinal, result),
            RunEvent::Settled { ordinal, stage } => self.set_stage(run, ordinal, stage),
            RunEvent::Stored(Ok(stored)) => {
                // Not if forgotten meanwhile: its going was told.
                if self.runs.contains_key(&run) {
                    self.tell_clients(&Notice::Run(stored));
                }
            }
            RunEvent::Stored(Err(e)) => {
                // Kept here all the same, and written with its next change.
                log(&format!("keeping run {}: {e}", hex(&run.0)));
            }
            RunEvent::Prompted { ordinal, result } => {
                let stage = match result {
                    Ok(()) => Stage::Prompted,
                    Err(why) => Stage::Failed { why, started: true },
                };
                self.set_stage(run, ordinal, stage);
            }
        }
    }

    fn resolved(&mut self, new: NewRun, repo: PathBuf, result: Result<vcs::StartPoint, Refusal>) {
        let Some(resolving) = self.resolving.remove(&new.run) else {
            return;
        };
        let from = match result {
            Ok(from) => from,
            Err(why) => {
                for (peer, id) in resolving.waiting {
                    self.reply(peer, id, Reply::Refused(why.clone()));
                }
                return;
            }
        };
        let created_at = now_ms();
        let members = new
            .agents
            .iter()
            .flat_map(|a| std::iter::repeat_n(a, usize::from(a.count)))
            .zip(0..)
            .map(|(agent, ordinal)| Member {
                ordinal,
                agent: agent.agent.clone(),
                mode: agent.mode.clone(),
                session: SessionId::from_v7(created_at, random()),
                stage: Stage::Waiting,
            })
            .collect();
        let prompts = (0..new
            .agents
            .iter()
            .map(|a| usize::from(a.count))
            .sum::<usize>())
            .map(|_| PromptId(random()))
            .collect();
        let kept = KeptRun {
            prompts,
            run: Run {
                run: new.run,
                created_at: UnixMillis(created_at),
                repo: new.repo,
                base: from.base.clone(),
                branch: from.branch.clone(),
                prompt: Excerpt::of(&core_schema::prompt::plain(&new.prompt)),
                cancelled: false,
                members,
            },
            fingerprint: resolving.fingerprint,
        };
        let put = self.run_store.put(kept.clone());
        let msgs = self.msgs.clone();
        let run = new.run;
        tokio::spawn(async move {
            let result = put.await.map_err(|e| e.to_string());
            let _ = msgs.send(Msg::Run(run, Box::new(RunEvent::Kept(result))));
        });
        self.runs.insert(
            run,
            Running {
                kept,
                waiting: resolving.waiting,
                stored: false,
                repo,
                from: Some(from),
                prompt: new.prompt,
                cancel: Arc::new(AtomicBool::new(false)),
            },
        );
    }

    /// The run is kept: whoever asked hears of it, and its members are
    /// made one after another.
    fn kept(&mut self, run: RunId, result: Result<(), String>) {
        if let Err(why) = result {
            let Some(running) = self.runs.remove(&run) else {
                return;
            };
            let refusal = Refusal::other(format!("the run cannot be kept: {why}"));
            for (peer, id) in running.waiting {
                self.reply(peer, id, Reply::Refused(refusal.clone()));
            }
            return;
        }
        let Some(running) = self.runs.get_mut(&run) else {
            return;
        };
        running.stored = true;
        let now = running.kept.run.clone();
        for (peer, id) in std::mem::take(&mut running.waiting) {
            self.reply(peer, id, Reply::Run(now.clone()));
        }
        self.tell_clients(&Notice::Run(now.clone()));
        let Some(running) = self.runs.get_mut(&run) else {
            return;
        };
        let Some(from) = running.from.take() else {
            return;
        };
        let root = self.root.path().to_owned();
        let repo = running.repo.clone();
        let cancel = running.cancel.clone();
        let members: Vec<(u8, SessionId)> =
            now.members.iter().map(|m| (m.ordinal, m.session)).collect();
        let msgs = self.msgs.clone();
        tokio::task::spawn_blocking(move || {
            for (ordinal, session) in members {
                let event = if cancel.load(Ordering::Acquire) {
                    RunEvent::Settled {
                        ordinal,
                        stage: Stage::Cancelled,
                    }
                } else {
                    let result = launch::worktree(&root, session, &repo, &from);
                    RunEvent::Prepared { ordinal, result }
                };
                let _ = msgs.send(Msg::Run(run, Box::new(event)));
            }
        });
    }

    /// A member's worktree is made: its worker starts, unless the run was
    /// cancelled meanwhile.
    fn prepared(&mut self, run: RunId, ordinal: u8, result: Result<Workspace, String>) {
        let workspace = match result {
            Ok(workspace) => workspace,
            Err(why) => {
                let why = format!("its worktree could not be made: {why}");
                return self.set_stage(
                    run,
                    ordinal,
                    Stage::Failed {
                        why,
                        started: false,
                    },
                );
            }
        };
        let Some(running) = self.runs.get(&run) else {
            return;
        };
        let Some(member) = running.kept.run.members.get(usize::from(ordinal)).cloned() else {
            return;
        };
        let command = match self.agent_command(&member.agent) {
            Ok(command) if !running.kept.run.cancelled => command,
            other => {
                let stage = match other {
                    Err(why) => Stage::Failed {
                        why: why.detail,
                        started: false,
                    },
                    Ok(_) => Stage::Cancelled,
                };
                return self.settle_without_session((run, ordinal), member.session, stage);
            }
        };
        let prompt = running.prompt.clone();
        let Some(&prompt_id) = running.kept.prompts.get(usize::from(ordinal)) else {
            let stage = Stage::Failed {
                why: "the run keeps no prompt for it".to_owned(),
                started: false,
            };
            return self.settle_without_session((run, ordinal), member.session, stage);
        };
        let session = member.session;
        let me = self.me(session);
        self.spawning.insert(
            session,
            Spawning {
                to: To::Run { run, ordinal },
                // Each member works in its own worktree.
                shell: super::companions::ShellPlan::Provide(None),
                caller: me,
                prompt,
                mode: member.mode.map(collab::Mode::Required),
                prompt_id,
                root: me,
                deadline: Instant::now() + self.settings.launch_timeout,
                attempt: super::Attempt::default(),
            },
        );
        let launch = Launch {
            root: self.root.path().to_owned(),
            worker: self.settings.worker.clone(),
            session,
            agent: member.agent,
            command,
            parent: None,
            budget: None,
            run: Some(RunMember { run, ordinal }),
            hc: self.config.terminal.hc.clone(),
        };
        self.launch(launch, Where::Ready(workspace));
    }

    /// A member's worker is up: it is a session now, and its prompt goes
    /// to it.
    pub(super) fn member_started(&mut self, (run, ordinal): (RunId, u8), spawning: Spawning) {
        self.set_stage(run, ordinal, Stage::Started);
        let session = spawning.caller.session;
        let Some(link) = self.link(session).cloned() else {
            return;
        };
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let started =
                collab::start(&link, spawning.mode, spawning.prompt, spawning.prompt_id).await;
            let result = match started {
                Ok(_) => Ok(()),
                Err(why) => Err(format!("its prompt could not be given: {why}")),
            };
            let event = RunEvent::Prompted { ordinal, result };
            let _ = msgs.send(Msg::Run(run, Box::new(event)));
        });
    }

    /// A member's worker did not start. Its worktree goes unless its
    /// session began, which the user may still want to look at.
    pub(super) fn member_failed(
        &mut self,
        (run, ordinal): (RunId, u8),
        session: SessionId,
        why: String,
    ) {
        if self.root.session_path(session).exists() {
            let stage = Stage::Failed { why, started: true };
            return self.set_stage(run, ordinal, stage);
        }
        let stage = Stage::Failed {
            why,
            started: false,
        };
        self.settle_without_session((run, ordinal), session, stage);
    }

    /// Settles a member that has no session, once its worktree is gone.
    fn settle_without_session(
        &self,
        (run, ordinal): (RunId, u8),
        session: SessionId,
        stage: Stage,
    ) {
        let root = self.root.path().to_owned();
        let msgs = self.msgs.clone();
        tokio::task::spawn_blocking(move || {
            throw_away(&root, session);
            let event = RunEvent::Settled { ordinal, stage };
            let _ = msgs.send(Msg::Run(run, Box::new(event)));
        });
    }

    /// Moves a member on, keeps that and tells the clients.
    fn set_stage(&mut self, run: RunId, ordinal: u8, stage: Stage) {
        let Some(running) = self.runs.get_mut(&run) else {
            return;
        };
        let Some(member) = running.kept.run.members.get_mut(usize::from(ordinal)) else {
            return;
        };
        if member.stage == stage {
            return;
        }
        member.stage = stage;
        if running.kept.run.is_settled() {
            running.prompt = Vec::new();
            running.repo = PathBuf::new();
        }
        let kept = running.kept.clone();
        let put = self.run_store.put(kept.clone());
        let msgs = self.msgs.clone();
        // Told once written: writes are made in turn, so are the notices.
        tokio::spawn(async move {
            let stored = put.await.map(|()| kept.run).map_err(|e| e.to_string());
            let _ = msgs.send(Msg::Run(run, Box::new(RunEvent::Stored(stored))));
        });
    }

    /// No more of the run's members start: told once written. One that
    /// cannot be written stays cancelled here (none of its members starts)
    /// and the client is told it was not kept.
    pub(super) async fn cancel_run(&mut self, run: RunId) -> Reply {
        if self.resolving.contains_key(&run) {
            return Reply::Refused(Refusal::new(
                Refused::RunInUse,
                "it is still being set up: ask again",
            ));
        }
        let Some(running) = self.runs.get_mut(&run).filter(|r| r.stored) else {
            return Reply::Refused(Refusal::new(Refused::NoSuchRun, "no such run"));
        };
        // Written each time asked: asking again is how one not kept is.
        running.kept.run.cancelled = true;
        running.cancel.store(true, Ordering::Release);
        let kept = running.kept.clone();
        if let Err(e) = self.run_store.put(kept.clone()).await {
            return Reply::Refused(Refusal::other(format!(
                "it is cancelled on the host, which could not keep that: {e}"
            )));
        }
        self.tell_clients(&Notice::Run(kept.run.clone()));
        Reply::Run(kept.run)
    }

    /// Forgets a run that has nothing left: none of its members will
    /// start, and none has a session.
    pub(super) async fn forget_run(&mut self, run: RunId) -> Reply {
        let Some(running) = self.runs.get(&run).filter(|r| r.stored) else {
            return Reply::Refused(Refusal::new(Refused::NoSuchRun, "no such run"));
        };
        let members = &running.kept.run.members;
        if !running.kept.run.is_settled()
            || members
                .iter()
                .any(|m| self.members.contains_key(&m.session))
        {
            return Reply::Refused(Refusal::new(
                Refused::RunInUse,
                "its members may still start, or have sessions: delete those first",
            ));
        }
        match self.run_store.remove(run).await {
            Ok(()) | Err(PortError::NotFound) => {}
            Err(e) => {
                return Reply::Refused(Refusal::other(format!("it cannot be forgotten: {e}")));
            }
        }
        self.runs.remove(&run);
        self.tell_clients(&Notice::RunGone(run));
        Reply::Done
    }

    /// A member's session was deleted: its run goes once nothing is left
    /// of it.
    pub(super) async fn member_deleted(&mut self, member: RunMember) {
        let Some(running) = self.runs.get(&member.run) else {
            return;
        };
        if !spent(&running.kept.run, |s| self.members.contains_key(&s)) {
            return;
        }
        if let Err(e) = self.run_store.remove(member.run).await {
            log(&format!("forgetting run {}: {e}", hex(&member.run.0)));
            return;
        }
        self.runs.remove(&member.run);
        self.tell_clients(&Notice::RunGone(member.run));
    }

    /// Answers with the run's members compared, read off the daemon's
    /// loop, each member on a task of its own.
    pub(super) fn run_summary(&self, (peer, id): (u64, u32), run: RunId) {
        let Some(running) = self.runs.get(&run).filter(|r| r.stored) else {
            let refusal = Refusal::new(Refused::NoSuchRun, "no such run");
            return self.reply(peer, id, Reply::Refused(refusal));
        };
        let members: Vec<(u8, Option<SessionId>)> = running
            .kept
            .run
            .members
            .iter()
            .map(|m| {
                let session = self.members.contains_key(&m.session).then_some(m.session);
                (m.ordinal, session)
            })
            .collect();
        let (root, msgs) = (self.root.clone(), self.msgs.clone());
        tokio::spawn(async move {
            let reading: Vec<_> = members
                .into_iter()
                .map(|(ordinal, session)| {
                    let root = root.clone();
                    let compared =
                        session.map(|s| tokio::spawn(async move { compare(&root, s).await }));
                    (ordinal, compared)
                })
                .collect();
            let mut summary = RunSummary {
                run,
                members: Vec::new(),
            };
            for (ordinal, compared) in reading {
                let compared = match compared {
                    Some(task) => Some(task.await.unwrap_or_else(|e| unreadable(&e.to_string()))),
                    None => None,
                };
                summary.members.push(MemberSummary { ordinal, compared });
            }
            let reply = Reply::RunSummary(summary);
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
    }

    fn tell_clients(&self, notice: &Notice) {
        for conn in self.clients() {
            conn.send(Control::Notice(notice.clone()));
        }
    }
}

fn unreadable(why: &str) -> Compared {
    Compared {
        stop: None,
        reply: None,
        closed: None,
        changes: Diff::Unreadable(why.to_owned()),
    }
}

/// What a member's session came to: its log, and its changes as the
/// Changes request reads them.
async fn compare(root: &StoreRoot, session: SessionId) -> Compared {
    let store = match SqliteEventStore::open(root, session, Access::Reader) {
        Ok(store) => store,
        Err(e) => return unreadable(&format!("its log cannot be opened: {e}")),
    };
    let closed = match collab::state(&store, StateKey::Closed).await {
        Ok(Some(StateField::Closed(closed))) => Some(closed),
        Ok(_) => None,
        Err(e) => return unreadable(&format!("its log cannot be read: {e}")),
    };
    let workspace = store.origin().workspace.clone();
    let log = collab::Log(store);
    let (last, reply) = match (log.last_ended().await, log.final_reply().await) {
        (Ok(last), Ok(reply)) => (last, reply),
        (Err(e), _) | (_, Err(e)) => return unreadable(&format!("its log cannot be read: {e}")),
    };
    let changes = match workspace.changes_source(closed.as_ref()) {
        Err(NoChanges::Discarded) => Diff::Discarded,
        Err(NoChanges::NotARepository) => Diff::Unreadable("it works in no repository".to_owned()),
        Ok(source) => {
            match tokio::task::spawn_blocking(move || super::changes::listed(&source, None)).await {
                Ok(Ok((_, files))) => Diff::Totals(super::changes::totals(&files)),
                Ok(Err(e)) => Diff::Unreadable(e.to_string()),
                Err(e) => Diff::Unreadable(e.to_string()),
            }
        }
    };
    Compared {
        stop: last.and_then(|(_, stop)| stop),
        reply: reply.map(|text| Excerpt::of(&text)),
        closed,
        changes,
    }
}

/// Where the run's members start. Blocking.
fn resolve(repo: &Path, base: Option<&str>) -> Result<vcs::StartPoint, Refusal> {
    vcs::start_point(repo, base).map_err(|e| match e {
        vcs::Error::Unresolved(detail) => Refusal::new(
            Refused::NoSuchBase {
                base: base.unwrap_or_default().to_owned(),
            },
            detail,
        ),
        other => Refusal::new(Refused::NotARepository, other.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use core_schema::collab::{Workspace, WorkspaceMode};
    use core_schema::run::{Member, Run, Stage};
    use store_sqlite::{KeptRun, SqliteEventStore, SqliteRunStore, StoreRoot};

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn kept(n: u8, stages: Vec<Stage>) -> KeptRun {
        KeptRun {
            run: Run {
                run: RunId([n; 16]),
                created_at: UnixMillis(u64::from(n)),
                repo: "app".to_owned(),
                base: "0".repeat(40),
                branch: Some("main".to_owned()),
                prompt: Excerpt::of("hello"),
                cancelled: false,
                members: stages
                    .into_iter()
                    .zip(0..)
                    .map(|(stage, ordinal)| Member {
                        ordinal,
                        agent: "echo".to_owned(),
                        mode: None,
                        session: SessionId([n * 16 + ordinal; 16]),
                        stage,
                    })
                    .collect(),
            },
            fingerprint: [n; 32],
            prompts: (0..=15).map(|o| PromptId([n * 16 + o; 16])).collect(),
        }
    }

    /// A log for `origin` with the prompt `id` in it, queued.
    async fn prompted_log(root: &StoreRoot, origin: &core_ports::SessionOrigin, id: PromptId) {
        let log = SqliteEventStore::create(root, origin).unwrap();
        let queued = core_schema::event::Persisted {
            created_seq: core_schema::ids::Seq(1),
            updated_seq: core_schema::ids::Seq(1),
            event: core_schema::event::Event::PromptQueued(core_schema::event::PromptQueued {
                id,
                turn_target: core_schema::ids::TurnId(1),
                content: Vec::new(),
            }),
        };
        let meta = core_ports::SessionMeta {
            fence_epoch: core_schema::ids::FenceEpoch(1),
            acp_version: 2,
            agent_session: None,
            next_seq: core_schema::ids::Seq(2),
            turn: core_schema::ids::TurnId(0),
            updated_at: UnixMillis(1),
        };
        core_ports::EventStore::write(&log, vec![queued], meta)
            .await
            .unwrap();
    }

    fn failed(started: bool) -> Stage {
        Stage::Failed {
            why: "no".to_owned(),
            started,
        }
    }

    /// What was under way when the host stopped fails and leaves no
    /// worktree without a session; a run with nothing left goes; one whose
    /// members never had sessions stays.
    #[tokio::test]
    async fn a_host_that_stopped_midway_starts_nothing_unasked() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoreRoot::new(dir.path().join("data"));
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet", "--initial-branch=main"]);
        git(&repo, &["commit", "--quiet", "--allow-empty", "-m", "one"]);
        let store = SqliteRunStore::open(&root).unwrap();

        let midway = kept(
            1,
            vec![
                Stage::Waiting,
                Stage::Started,
                Stage::Prompted,
                Stage::Started,
                Stage::Waiting,
            ],
        );
        let [waiting, started, prompted, given, given_waiting] =
            [0, 1, 2, 3, 4].map(|i| midway.run.members[i].session);
        let from = vcs::start_point(&repo, None).unwrap();
        launch::worktree(root.path(), waiting, &repo, &from).unwrap();
        let tree = launch::worktree_dir(root.path(), waiting);
        assert!(tree.is_dir());
        let mut origin = testkit::contract::origin(started);
        origin.workspace = Workspace {
            mode: WorkspaceMode::Direct,
            path: dir.path().to_string_lossy().into_owned(),
            base: None,
            dirs: Vec::new(),
            source: None,
        };
        // Its log has a prompt, but not the run's.
        prompted_log(&root, &origin, PromptId([0xee; 16])).await;
        // The host stopped once the worker had taken its prompt: kept as
        // started, or still as waiting.
        for (session, ordinal) in [(given, 3), (given_waiting, 4)] {
            let mut taken = origin.clone();
            taken.session = session;
            prompted_log(&root, &taken, midway.prompts[ordinal]).await;
        }
        let spent = kept(2, vec![Stage::Prompted, failed(true)]);
        let never = kept(3, vec![failed(false), Stage::Cancelled]);
        for run in [&midway, &spent, &never] {
            store.put(run.clone()).await.unwrap();
        }

        let exists = |s: SessionId| [started, prompted, given, given_waiting].contains(&s);
        let runs = recover(&root, &store, exists).await.unwrap();
        assert_eq!(
            runs.keys().copied().collect::<Vec<_>>(),
            [midway.run.run, never.run.run]
        );
        let stages: Vec<Stage> = runs[&midway.run.run]
            .kept
            .run
            .members
            .iter()
            .map(|m| m.stage.clone())
            .collect();
        assert_eq!(
            stages,
            [
                Stage::Failed {
                    why: "the host stopped before it started".to_owned(),
                    started: false
                },
                Stage::Failed {
                    why: "the host stopped before its prompt was given".to_owned(),
                    started: true
                },
                Stage::Prompted,
                // Its log has the prompt: given, and not given again.
                Stage::Prompted,
                Stage::Prompted,
            ]
        );
        assert!(!tree.exists());
        let kept_now: Vec<KeptRun> = store.all().await.unwrap();
        assert_eq!(kept_now.len(), 2);
        assert_eq!(kept_now[0].run, runs[&midway.run.run].kept.run);
        assert_eq!(kept_now[1], never);
    }
}
