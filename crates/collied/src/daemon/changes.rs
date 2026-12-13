//! What a session changed in its workspace (design §6): its files listed a
//! page at a time, each listing of one state of them, so the pages of one
//! listing and the patches read on Bulk agree.

use std::path::PathBuf;

use core_ports::{EventStore as _, WorkerIpc};
use core_schema::control::{
    CHANGES_PAGE, ChangeTotals, ChangesFrom, ChangesPage, Refusal, Refused, Reply,
};
use core_schema::event::{Closed, Event, StateField};
use core_schema::ids::SessionId;
use store_sqlite::{Access, OpenError, SqliteEventStore, StoreRoot};

use super::{Daemon, Msg};

/// A page stops growing once its paths take this much, however few files
/// it has: the most a page's reply is, whatever the paths are like.
const PAGE_PATHS: usize = 1 << 20;

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    /// Answers with a page of the session's changes, off the daemon's loop.
    pub(super) fn changes(
        &self,
        (peer, id): (u64, u32),
        session: SessionId,
        more_of: Option<ChangesFrom>,
    ) {
        let (root, msgs) = (self.root.clone(), self.msgs.clone());
        tokio::spawn(async move {
            let reply = match page(&root, session, more_of).await {
                Ok(page) => Reply::Changes(page),
                Err(why) => Reply::Refused(why),
            };
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
    }
}

/// Where a session's changes are read: its workspace, from its base to
/// what the workspace holds; once its work landed, its repository, to the
/// landed commit.
pub(crate) struct Reading {
    pub(crate) dir: PathBuf,
    pub(crate) base: String,
    pub(crate) landed: Option<String>,
}

pub(crate) async fn reading(store: &SqliteEventStore) -> Result<Reading, Refusal> {
    let workspace = store.origin().workspace.clone();
    let Some(base) = workspace.base else {
        return Err(Refusal::new(
            Refused::NotARepository,
            format!("{} is in no repository", workspace.path),
        ));
    };
    let log = store_sqlite::read_all(store)
        .await
        .map_err(|e| Refusal::other(format!("its log cannot be read: {e}")))?;
    let closed = log.into_iter().rev().find_map(|p| match p.event {
        Event::StateUpdate(StateField::Closed(closed)) => Some(closed),
        _ => None,
    });
    match (closed, workspace.source) {
        (None, _) => Ok(Reading {
            dir: PathBuf::from(workspace.path),
            base,
            landed: None,
        }),
        (Some(Closed::Landed { commit, .. }), Some(source)) => Ok(Reading {
            dir: PathBuf::from(source.repo),
            base,
            landed: Some(commit),
        }),
        (Some(_), _) => Err(Refusal::new(
            Refused::SessionClosed,
            "its worktree was discarded, and its changes with it",
        )),
    }
}

async fn page(
    root: &StoreRoot,
    session: SessionId,
    more_of: Option<ChangesFrom>,
) -> Result<ChangesPage, Refusal> {
    let store = match SqliteEventStore::open(root, session, Access::Reader) {
        Ok(store) => store,
        Err(OpenError::Missing(_)) => {
            return Err(Refusal::new(Refused::NoSuchSession, "no such session"));
        }
        Err(e) => return Err(Refusal::other(format!("its log cannot be opened: {e}"))),
    };
    let Reading { dir, base, landed } = reading(&store).await?;
    let (at, after) = match more_of {
        Some(ChangesFrom { at, after }) if vcs::is_id(&at) => (Some(at), after),
        Some(ChangesFrom { at, .. }) => {
            return Err(Refusal::other(format!("{at:?} is no state of a workspace")));
        }
        None => (None, 0),
    };
    let from = base.clone();
    let (at, files) = tokio::task::spawn_blocking(move || {
        let dir = dir.as_path();
        let at = match (landed, at) {
            (Some(landed), _) => landed,
            (None, Some(at)) => at,
            (None, None) => vcs::state(dir)?,
        };
        let files = vcs::changes(dir, &from, &at)?;
        Ok::<_, vcs::Error>((at, files))
    })
    .await
    .map_err(|e| Refusal::other(e.to_string()))?
    .map_err(|e| Refusal::other(format!("its changes cannot be read: {e}")))?;
    let total = ChangeTotals {
        files: u32::try_from(files.len()).unwrap_or(u32::MAX),
        added: files.iter().filter_map(|f| f.lines).map(|l| l.0).sum(),
        removed: files.iter().filter_map(|f| f.lines).map(|l| l.1).sum(),
    };
    let start = (after as usize).min(files.len());
    let mut taken = 0;
    let mut bytes = 0;
    for file in &files[start..] {
        bytes += file.path.len() + file.from.as_ref().map_or(0, String::len);
        if taken == CHANGES_PAGE as usize || (taken > 0 && bytes > PAGE_PATHS) {
            break;
        }
        taken += 1;
    }
    let more = start + taken < files.len();
    let mut files = files;
    files.truncate(start + taken);
    files.drain(..start);
    Ok(ChangesPage {
        base,
        at,
        total,
        files,
        more,
    })
}
