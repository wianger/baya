//! Ending a worktree session for good (design §6, G-2): landing its work
//! on the branch it came from, or throwing its worktree away. Each runs off
//! the daemon's loop, one of a session at a time, while no worker runs the
//! session or anything else in its workspace; only work brought into its
//! branch, or a discard, closes it. The order is integrate, then the mark
//! (`acp-worker close`, the log's one writer), then cleanup, best-effort
//! and idempotent.

use std::path::PathBuf;
use std::sync::Arc;

use core_ports::{EventStore as _, WorkerIpc};
use core_schema::collab::{Liveness, Workspace, WorkspaceMode};
use core_schema::control::{AtRisk, Integration, Landed, NAMED_PATHS, Refusal, Refused, Reply};
use core_schema::event::{Closed, Persisted, StateField, StateKey};
use core_schema::hex::hex;
use core_schema::ids::{Seq, SessionId, TermId};
use store_sqlite::{Access, SqliteEventStore, StoreRoot};

use super::{Daemon, Msg, log};
use crate::launch;
use crate::shells::Shells;

/// What closing a session works with, off the daemon's loop.
struct Job {
    root: StoreRoot,
    worker: PathBuf,
    session: SessionId,
    workspace: Workspace,
    /// The host's companion shells, if it makes them.
    shells: Option<Arc<dyn Shells>>,
    /// The tags of the companions the user said to stop.
    stop: Vec<String>,
    /// Where the other sessions and launches work, as closing began.
    others: Vec<(SessionId, PathBuf)>,
}

impl Job {
    /// The companions running in the worktree, every one of them said to
    /// be stopped; refused, naming the others, if not.
    async fn shells_said(&self) -> Result<Vec<(TermId, String)>, Refusal> {
        match &self.shells {
            Some(shells) => crate::shells::open_in(&**shells, self.session, &self.stop).await,
            None => Ok(Vec::new()),
        }
    }

    /// Stops the companions said to be, before the worktree goes.
    async fn stop_shells(&self) -> Result<(), String> {
        let Some(shells) = &self.shells else {
            return Ok(());
        };
        let said = crate::shells::open_in(&**shells, self.session, &self.stop)
            .await
            .map_err(|r| r.detail)?;
        crate::shells::stop_all(&**shells, said).await
    }

    fn dir(&self) -> PathBuf {
        PathBuf::from(&self.workspace.path)
    }

    /// Refused while another session or a launch works inside the
    /// worktree: removing it would take their workspace.
    async fn not_shared(&self) -> Result<(), Refusal> {
        let (dir, others) = (self.dir(), self.others.clone());
        let mut users = blocking(move || collie_config::inside(&dir, &others))
            .await?
            .map_err(|why| {
                Refusal::new(
                    Refused::WorkspaceShared,
                    format!("who works in it cannot be told, so it stays: {why}"),
                )
            })?;
        users.sort_unstable();
        users.dedup();
        match users.first() {
            None => Ok(()),
            Some(other) => Err(Refusal::new(
                Refused::WorkspaceShared,
                format!("{} works in it: delete or move it first", hex(&other.0)),
            )),
        }
    }

    /// The session's own branch, and its jj workspace's name.
    fn own(&self) -> String {
        launch::own_branch(self.session)
    }

    /// The branch it came from, to land on.
    fn into(&self) -> Option<String> {
        self.workspace
            .source
            .as_ref()
            .and_then(|s| s.branch.clone())
    }

    /// What reading what its worktree holds needs.
    fn holding(&self) -> Holding {
        Holding {
            dir: self.dir(),
            base: self.workspace.base.clone(),
            into: self.into(),
            own: self.own(),
        }
    }

    /// Closes the session: the events that wrote in its log.
    async fn mark(&self, closed: &Closed) -> Result<Vec<Persisted>, Refusal> {
        let store = SqliteEventStore::open(&self.root, self.session, Access::Reader)
            .map_err(|e| Refusal::other(format!("its log cannot be opened: {e}")))?;
        let before = store
            .max_updated_seq()
            .await
            .map_err(|e| Refusal::other(format!("its log cannot be read: {e}")))?;
        launch::close(&self.worker, self.root.path(), self.session, closed)
            .await
            .map_err(Refusal::other)?;
        store_sqlite::read_after(&store, before.unwrap_or(Seq(0)))
            .await
            .map_err(|e| Refusal::other(format!("its log cannot be read: {e}")))
    }
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    /// A client lands a stopped worktree session's work: [`Reply::Landed`].
    pub(super) fn land(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        (at, message, integrate): (String, String, bool),
        stop: Vec<String>,
    ) -> Result<(), Refusal> {
        let job = self.closing(session, stop)?;
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let mut wrote = Vec::new();
            let reply = match land(&job, (at, message, integrate), &mut wrote).await {
                Ok(landed) => Reply::Landed(landed),
                Err(why) => Reply::Refused(why),
            };
            let _ = msgs.send(Msg::Closing { session, wrote });
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
        Ok(())
    }

    /// A client asks what discarding a stopped worktree session's worktree
    /// loses ([`Reply::AtRisk`]), or discards it ([`Reply::Discarded`]).
    pub(super) fn discard(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        accept: Option<String>,
        stop: Vec<String>,
    ) -> Result<(), Refusal> {
        let job = self.closing(session, stop)?;
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let mut wrote = Vec::new();
            let reply = discard(&job, accept, &mut wrote)
                .await
                .unwrap_or_else(Reply::Refused);
            let _ = msgs.send(Msg::Closing { session, wrote });
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
        Ok(())
    }

    /// Landing or discarding `session` ended, having written `wrote` in its
    /// log: it may be resumed or deleted again, and its clients and index
    /// hear what its log says now.
    pub(super) fn closing_ended(&mut self, session: SessionId, wrote: &[Persisted]) {
        self.reserved.remove(&session);
        // The close was written by a one-shot holding the session's lock:
        // a look at the workers meanwhile took it for one starting. It has
        // let go; another look says whether anything else holds it.
        if self.found_starting.remove(&session) {
            self.scan();
        }
        self.closing_dirs
            .lock()
            .expect("closing dirs")
            .remove(&session);
        for persisted in wrote {
            self.inbox_event(session, persisted);
        }
        if let Some(row) = self.rows.get_mut(&session).filter(|_| !wrote.is_empty()) {
            // Closing dropped what waited.
            row.queued = 0;
        }
        self.index_session(session);
        self.touch(session);
    }

    /// Whether `session` may be landed or discarded now: it is taken for
    /// that until [`Daemon::closing_ended`].
    fn closing(&mut self, session: SessionId, stop: Vec<String>) -> Result<Job, Refusal> {
        if !self.scanned {
            return Err(Refusal::new(
                Refused::HostStarting,
                "the host is still looking for its live workers; retry",
            ));
        }
        let member = self
            .members
            .get(&session)
            .ok_or_else(|| Refusal::new(Refused::NoSuchSession, "no such session"))?;
        if member.workspace.mode != WorkspaceMode::Worktree {
            return Err(Refusal::new(
                Refused::NotAWorktree,
                "only a session in a worktree of its own lands or is discarded",
            ));
        }
        if let Some(reserved) = self.reserved.get(&session) {
            return Err(reserved.refusal());
        }
        if self.running(session) {
            return Err(Refusal::new(
                Refused::SessionLive,
                "it is live: shut it down first",
            ));
        }
        // Who works where, inside it or not: the job looks, off the loop.
        // What begins after this is refused by the reservation instead.
        let others = self.workers_besides(session);
        self.closing_dirs
            .lock()
            .expect("closing dirs")
            .insert(session, PathBuf::from(&member.workspace.path));
        let job = Job {
            root: self.root.clone(),
            worker: self.settings.worker.clone(),
            session,
            workspace: member.workspace.clone(),
            shells: self.shells(),
            stop,
            others,
        };
        self.reserved.insert(session, super::Reserved::Closing);
        Ok(job)
    }

    /// A worker runs `session`, or is starting.
    fn running(&self, session: SessionId) -> bool {
        self.liveness(session) != Liveness::Dead
            || self.conns.contains_key(&session)
            || self.starting(session)
    }
}

async fn land(
    job: &Job,
    (at, message, integrate): (String, String, bool),
    wrote: &mut Vec<Persisted>,
) -> Result<Landed, Refusal> {
    if ended(&job.root, job.session).await?.is_some() {
        return Err(closed_already());
    }
    // A shell not said to be stopped holds it up before anything is done.
    job.not_shared().await?;
    job.shells_said().await?;
    let into = job.into();
    let landed = {
        let (dir, own, into) = (job.dir(), job.own(), into.clone());
        let how = if integrate {
            vcs::Landing::Integrate
        } else {
            vcs::Landing::CommitOnly
        };
        blocking(move || vcs::land(&dir, &own, &at, &message, into.as_deref(), how))
            .await?
            .map_err(|e| match e {
                vcs::Error::Changed => Refusal::new(
                    Refused::WorkspaceChanged,
                    "it changed since its changes were listed: review them again",
                ),
                vcs::Error::Conflicted(paths) => Refusal::other(format!(
                    "conflicts are not resolved in {}: resolve them, then land",
                    named(&paths)
                )),
                vcs::Error::Staged(paths) => Refusal::other(format!(
                    "{} staged unlike the files themselves, which landing would lose: stage or restore them, then land",
                    named(&paths)
                )),
                e => Refusal::other(format!("landing failed: {e}")),
            })?
    };
    let integration = integration(landed.integrated);
    let closed = matches!(
        integration,
        Integration::Already | Integration::FastForward | Integration::Merged { .. }
    );
    if let (true, Some(branch)) = (closed, &into) {
        let mark = Closed::Landed {
            commit: landed.commit.clone(),
            into: branch.clone(),
        };
        wrote.extend(job.mark(&mark).await.map_err(|why| {
            Refusal::other(format!(
                "it landed as {} in {branch}, but closing it failed; land again: {}",
                landed.commit, why.detail
            ))
        })?);
        let (dir, own, commit) = (job.dir(), job.own(), landed.commit.clone());
        match job.stop_shells().await {
            // Its worktree stays, for a discard later.
            Err(why) => log(&format!("not retiring {}: {why}", job.workspace.path)),
            Ok(()) => match blocking(move || vcs::retire(&dir, &own, &commit)).await {
                // Files it ignores, or written since: kept, for a discard
                // the user confirms.
                Ok(Ok(()) | Err(vcs::Error::Changed)) => {}
                Ok(Err(e)) => log(&format!("retiring {}: {e}", job.workspace.path)),
                Err(e) => log(&format!("retiring {}: {}", job.workspace.path, e.detail)),
            },
        }
    }
    Ok(Landed {
        commit: landed.commit,
        branch: landed.branch,
        into,
        integration,
        closed,
    })
}

/// What discarding would lose; with `accept`, the token of what it would
/// lose as the user saw it, the discard, while that is still so. A closed
/// session's worktree left behind is discarded too, without closing it
/// again.
async fn discard(
    job: &Job,
    accept: Option<String>,
    wrote: &mut Vec<Persisted>,
) -> Result<Reply, Refusal> {
    let ended = ended(&job.root, job.session).await?;
    let dir = job.dir();
    if !dir.try_exists().unwrap_or(true) {
        return match (ended, accept) {
            (Some(Closed::Discarded { kept }), Some(_)) => Ok(Reply::Discarded { kept }),
            (Some(Closed::Landed { .. }), Some(_)) => Ok(Reply::Discarded { kept: None }),
            (Some(_), None) => Err(closed_already()),
            (None, _) => Err(Refusal::other(format!("{} is gone", dir.display()))),
        };
    }
    let (risk, branch) = at_risk(job, ended.as_ref()).await?;
    let Some(accept) = accept else {
        return Ok(Reply::AtRisk(risk));
    };
    if accept != risk.token {
        return Err(Refusal::new(
            Refused::WorkspaceChanged,
            "it changed since what discarding loses was shown: look again",
        ));
    }
    // Its shells stop before anything is closed or removed; what they
    // write as they go is looked at again.
    job.not_shared().await?;
    job.shells_said().await?;
    job.stop_shells()
        .await
        .map_err(|why| Refusal::other(format!("nothing was discarded: {why}")))?;
    if at_risk(job, ended.as_ref()).await?.0.token != accept {
        return Err(Refusal::new(
            Refused::WorkspaceChanged,
            "its shells changed it as they stopped (they are stopped now): look again",
        ));
    }
    if ended.is_none() {
        let closed = Closed::Discarded {
            kept: risk.kept.clone(),
        };
        wrote.extend(job.mark(&closed).await?);
        // Marking takes a while: looked at once more, right before.
        if at_risk(job, Some(&closed)).await?.0.token != accept {
            return Err(Refusal::new(
                Refused::WorkspaceChanged,
                "it is closed, but its worktree changed meanwhile and was kept: look again \
                 and discard again",
            ));
        }
    }
    // Looked at once more as the last thing before it goes, in the same
    // job: a write meanwhile keeps it.
    let holding = job.holding();
    blocking(move || {
        vcs::discard_worktree(&holding.dir, &holding.own, branch.as_deref(), || {
            holding.unchanged(&accept)
        })
    })
    .await?
    .map_err(|e| match e {
        vcs::Error::Changed => Refusal::new(
            Refused::WorkspaceChanged,
            "it is closed, but its worktree changed meanwhile and was kept: look again and \
             discard again",
        ),
        e => Refusal::other(format!(
            "it is closed, but its worktree was not removed; discard again: {e}"
        )),
    })?;
    Ok(Reply::Discarded { kept: risk.kept })
}

/// Where a worktree is, and what its work is counted against: what
/// reading what it holds needs, off the loop.
#[derive(Clone)]
struct Holding {
    dir: PathBuf,
    base: Option<String>,
    into: Option<String>,
    own: String,
}

/// What the worktree holds now, read at once (blocking), and its token.
struct Held {
    risk: vcs::AtRisk,
    kept: Option<String>,
    token: String,
}

impl Holding {
    /// Reads it: its files' state, its head, its real index, what it
    /// ignores, and its own branch's commit (git), which a discard deletes
    /// only while it is still there. All of it names the token.
    fn read(&self) -> Result<Held, vcs::Error> {
        let risk = match &self.base {
            Some(base) => vcs::at_risk(&self.dir, &self.own, base, self.into.as_deref())?,
            None => vcs::AtRisk::default(),
        };
        let state = vcs::state(&self.dir)?;
        let head = vcs::head(&self.dir)?;
        let kept = vcs::kept(&self.dir)?;
        let mut token = blake3::Hasher::new();
        let branch = risk.branch.clone().unwrap_or_default();
        for part in [&state, &head, &branch, &risk.extra, &risk.index]
            .into_iter()
            .chain(&risk.changed)
            .chain(&risk.ignored)
        {
            token.update(part.as_bytes());
            token.update(b"\0");
        }
        token.update(&risk.unlanded.to_le_bytes());
        Ok(Held {
            risk,
            kept,
            token: token.finalize().to_hex()[..32].to_owned(),
        })
    }

    /// Refused unless it still holds what `token` named.
    fn unchanged(&self, token: &str) -> Result<(), vcs::Error> {
        if self.read()?.token == token {
            Ok(())
        } else {
            Err(vcs::Error::Changed)
        }
    }
}

/// What discarding the worktree would lose now, named by a token of all
/// it holds ([`Holding::read`]), and its own branch's commit.
async fn at_risk(job: &Job, ended: Option<&Closed>) -> Result<(AtRisk, Option<String>), Refusal> {
    let holding = job.holding();
    let Held { risk, kept, token } = blocking(move || holding.read())
        .await?
        .map_err(|e| Refusal::other(format!("what it holds cannot be read: {e}")))?;
    let count = |paths: &[String]| u32::try_from(paths.len()).unwrap_or(u32::MAX);
    let named = |mut paths: Vec<String>| {
        paths.truncate(NAMED_PATHS);
        paths
    };
    let at = risk.branch.clone();
    let shown = AtRisk {
        changed: count(&risk.changed),
        unlanded: risk.unlanded,
        ignored: count(&risk.ignored),
        paths: named(risk.changed),
        ignored_paths: named(risk.ignored),
        // A closed session's change was kept when it closed.
        kept: match ended {
            Some(Closed::Discarded { kept }) => kept.clone(),
            Some(Closed::Landed { .. }) => None,
            None => kept,
        },
        token,
    };
    Ok((shown, at))
}

/// `paths` as a refusal names them: the first few, and how many more.
fn named(paths: &[String]) -> String {
    let shown: Vec<&str> = paths.iter().take(5).map(String::as_str).collect();
    match paths.len().saturating_sub(5) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// How `session` ended for good, as its log says, if it did.
pub(super) async fn ended(root: &StoreRoot, session: SessionId) -> Result<Option<Closed>, Refusal> {
    let store = SqliteEventStore::open(root, session, Access::Reader)
        .map_err(|e| Refusal::other(format!("its log cannot be opened: {e}")))?;
    match crate::collab::state(&store, StateKey::Closed).await {
        Ok(Some(StateField::Closed(closed))) => Ok(Some(closed)),
        Ok(_) => Ok(None),
        Err(e) => Err(Refusal::other(format!("its log cannot be read: {e}"))),
    }
}

pub(super) fn closed_already() -> Refusal {
    Refusal::new(
        Refused::SessionClosed,
        "its work landed or its worktree was discarded",
    )
}

fn integration(integrated: vcs::Integration) -> Integration {
    match integrated {
        vcs::Integration::NotAsked => Integration::NotAsked,
        vcs::Integration::Already => Integration::Already,
        vcs::Integration::FastForward => Integration::FastForward,
        vcs::Integration::Merged { merge } => Integration::Merged { merge },
        vcs::Integration::NoBranch => Integration::NoBranch,
        vcs::Integration::CheckedOut { worktree } => Integration::CheckedOut {
            worktree: worktree.to_string_lossy().into_owned(),
        },
        vcs::Integration::Conflicts { paths } => Integration::Conflicts { paths },
        vcs::Integration::Moved => Integration::Moved,
        vcs::Integration::Altered => Integration::Altered,
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Refusal> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Refusal::other(e.to_string()))
}
