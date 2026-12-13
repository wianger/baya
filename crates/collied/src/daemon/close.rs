//! Ending a worktree session for good (design §6, G-2): landing its work
//! on the branch it came from, or throwing its worktree away. Each runs off
//! the daemon's loop, one of a session at a time, while no worker runs the
//! session or anything else in its workspace; only work brought into its
//! branch, or a discard, closes it. The order is integrate, then the mark
//! (`acp-worker close`, the log's one writer), then cleanup, best-effort
//! and idempotent.

use std::path::PathBuf;

use core_ports::WorkerIpc;
use core_schema::collab::{Liveness, Workspace, WorkspaceMode};
use core_schema::control::{Integration, Landed, NAMED_PATHS, Refusal, Refused, Reply};
use core_schema::event::{Closed, Event, StateField};
use core_schema::hex::hex;
use core_schema::ids::SessionId;
use store_sqlite::{Access, SqliteEventStore, StoreRoot};

use super::{Daemon, Msg, log};
use crate::launch;

/// What closing a session works with, off the daemon's loop.
struct Job {
    root: StoreRoot,
    worker: PathBuf,
    session: SessionId,
    workspace: Workspace,
}

impl Job {
    fn dir(&self) -> PathBuf {
        PathBuf::from(&self.workspace.path)
    }

    /// The session's own branch, and its jj workspace's name.
    fn own(&self) -> String {
        format!("collie-{}", hex(&self.session.0))
    }

    /// The branch it came from, to land on.
    fn into(&self) -> Option<String> {
        self.workspace
            .source
            .as_ref()
            .and_then(|s| s.branch.clone())
    }

    async fn mark(&self, closed: &Closed) -> Result<(), Refusal> {
        launch::close(&self.worker, self.root.path(), self.session, closed)
            .await
            .map_err(Refusal::other)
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
    ) -> Result<(), Refusal> {
        let job = self.closing(session)?;
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let reply = match land(&job, at, message, integrate).await {
                Ok(landed) => Reply::Landed(landed),
                Err(why) => Reply::Refused(why),
            };
            let _ = msgs.send(Msg::Closing(session));
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
        Ok(())
    }

    /// A client discards a stopped worktree session's worktree:
    /// [`Reply::Discarded`].
    pub(super) fn discard(
        &mut self,
        (peer, id): (u64, u32),
        session: SessionId,
        force: bool,
    ) -> Result<(), Refusal> {
        let job = self.closing(session)?;
        let msgs = self.msgs.clone();
        tokio::spawn(async move {
            let reply = match discard(&job, force).await {
                Ok(kept) => Reply::Discarded { kept },
                Err(why) => Reply::Refused(why),
            };
            let _ = msgs.send(Msg::Closing(session));
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
        Ok(())
    }

    /// Landing or discarding `session` ended: it may run, be resumed or be
    /// deleted again, and what its log says now is indexed.
    pub(super) fn closing_ended(&mut self, session: SessionId) {
        self.closing.remove(&session);
        self.index_session(session);
        self.touch(session);
    }

    /// Whether `session` may be landed or discarded now: it is taken for
    /// that until [`Daemon::closing_ended`].
    fn closing(&mut self, session: SessionId) -> Result<Job, Refusal> {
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
        if self.closing.contains(&session) {
            return Err(Refusal::new(
                Refused::SessionBusy,
                "it is being landed or discarded already",
            ));
        }
        if self.running(session) {
            return Err(Refusal::new(
                Refused::SessionLive,
                "it is live: shut it down first",
            ));
        }
        let path = &member.workspace.path;
        if let Some(other) = self.members.iter().find(|(other, m)| {
            **other != session && &m.workspace.path == path && self.running(**other)
        }) {
            return Err(Refusal::new(
                Refused::WorkspaceShared,
                format!("{} works in it: shut it down first", hex(&other.0.0)),
            ));
        }
        let job = Job {
            root: self.root.clone(),
            worker: self.settings.worker.clone(),
            session,
            workspace: member.workspace.clone(),
        };
        self.closing.insert(session);
        Ok(job)
    }

    /// A worker runs `session`, or is starting.
    fn running(&self, session: SessionId) -> bool {
        self.liveness(session) != Liveness::Dead
            || self.conns.contains_key(&session)
            || self.spawning.contains_key(&session)
    }
}

async fn land(job: &Job, at: String, message: String, integrate: bool) -> Result<Landed, Refusal> {
    if ended(&job.root, job.session).await?.is_some() {
        return Err(closed_already());
    }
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
                e => Refusal::other(format!("landing failed: {e}")),
            })?
    };
    let integration = integration(landed.integrated);
    let closed = matches!(
        integration,
        Integration::Already | Integration::FastForward | Integration::Merged { .. }
    );
    if let (true, Some(branch)) = (closed, &into) {
        job.mark(&Closed::Landed {
            commit: landed.commit.clone(),
            into: branch.clone(),
        })
        .await
        .map_err(|why| {
            Refusal::other(format!(
                "it landed as {} in {branch}, but closing it failed; land again: {}",
                landed.commit, why.detail
            ))
        })?;
        let (dir, own, commit) = (job.dir(), job.own(), landed.commit.clone());
        match blocking(move || vcs::retire(&dir, &own, &commit)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => log(&format!("retiring {}: {e}", job.workspace.path)),
            Err(e) => log(&format!("retiring {}: {}", job.workspace.path, e.detail)),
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

/// Discards the worktree: the change jj keeps, if any. A closed session's
/// worktree left behind is discarded too, without closing it again.
async fn discard(job: &Job, force: bool) -> Result<Option<String>, Refusal> {
    let ended = ended(&job.root, job.session).await?;
    let dir = job.dir();
    let present = dir.try_exists().unwrap_or(true);
    if !present {
        return match ended {
            Some(Closed::Discarded { kept }) => Ok(kept),
            Some(Closed::Landed { .. }) => Ok(None),
            None => Err(Refusal::other(format!("{} is gone", dir.display()))),
        };
    }
    if !force {
        at_risk(job).await?;
    }
    let kept = match &ended {
        Some(Closed::Discarded { kept }) => kept.clone(),
        Some(Closed::Landed { .. }) => None,
        None => {
            let kept = {
                let dir = dir.clone();
                blocking(move || vcs::kept(&dir))
                    .await?
                    .map_err(|e| Refusal::other(format!("what it holds cannot be read: {e}")))?
            };
            job.mark(&Closed::Discarded { kept: kept.clone() }).await?;
            kept
        }
    };
    let own = job.own();
    blocking(move || vcs::discard_worktree(&dir, &own))
        .await?
        .map_err(|e| {
            Refusal::other(format!(
                "it is closed, but its worktree was not removed; discard again: {e}"
            ))
        })?;
    Ok(kept)
}

/// Refuses when discarding would lose anything.
async fn at_risk(job: &Job) -> Result<(), Refusal> {
    let Some(base) = job.workspace.base.clone() else {
        return Ok(());
    };
    let (dir, into) = (job.dir(), job.into());
    let risk = blocking(move || vcs::at_risk(&dir, &base, into.as_deref()))
        .await?
        .map_err(|e| Refusal::other(format!("what it holds cannot be read: {e}")))?;
    if risk.is_empty() {
        return Ok(());
    }
    let changed = u32::try_from(risk.changed.len()).unwrap_or(u32::MAX);
    let detail = format!(
        "discarding loses {changed} changed files, {} commits not landed and {} ignored files",
        risk.unlanded,
        risk.ignored.len()
    );
    let mut paths = risk.changed;
    paths.truncate(NAMED_PATHS);
    let mut ignored = risk.ignored;
    ignored.truncate(NAMED_PATHS);
    Err(Refusal::new(
        Refused::WouldLose {
            changed,
            paths,
            unlanded: risk.unlanded,
            ignored,
        },
        detail,
    ))
}

/// How `session` ended for good, as its log says, if it did.
pub(super) async fn ended(root: &StoreRoot, session: SessionId) -> Result<Option<Closed>, Refusal> {
    let store = SqliteEventStore::open(root, session, Access::Reader)
        .map_err(|e| Refusal::other(format!("its log cannot be opened: {e}")))?;
    let log = store_sqlite::read_all(&store)
        .await
        .map_err(|e| Refusal::other(format!("its log cannot be read: {e}")))?;
    Ok(log.into_iter().rev().find_map(|p| match p.event {
        Event::StateUpdate(StateField::Closed(closed)) => Some(closed),
        _ => None,
    }))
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
