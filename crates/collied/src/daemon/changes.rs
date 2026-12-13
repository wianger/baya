//! What a session changed in its workspace (design §6): its files listed a
//! page at a time, each listing of one state of them, so the pages of one
//! listing and the patches read on Bulk agree.

use std::path::Path;

use core_ports::{EventStore as _, WorkerIpc};
use core_schema::collab::{ChangesSource, FileChange, NoChanges};
use core_schema::control::{
    CHANGES_PAGE, ChangeTotals, ChangesFrom, ChangesPage, Refusal, Refused, Reply,
};
use core_schema::event::{Event, StateField};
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

/// Where the changes of the session `store` holds are read.
pub(crate) async fn reading(store: &SqliteEventStore) -> Result<ChangesSource, Refusal> {
    let workspace = &store.origin().workspace;
    let log = store_sqlite::read_all(store)
        .await
        .map_err(|e| Refusal::other(format!("its log cannot be read: {e}")))?;
    let closed = log.into_iter().rev().find_map(|p| match p.event {
        Event::StateUpdate(StateField::Closed(closed)) => Some(closed),
        _ => None,
    });
    workspace
        .changes_source(closed.as_ref())
        .map_err(|no| match no {
            NoChanges::NotARepository => Refusal::new(
                Refused::NotARepository,
                format!("{} is in no repository", workspace.path),
            ),
            NoChanges::Discarded => Refusal::new(
                Refused::SessionClosed,
                "its worktree was discarded, and its changes with it",
            ),
        })
}

/// The files changed as `source` says, at `at` or as they are now, and
/// the state they were taken at. Blocking.
pub(super) fn listed(
    source: &ChangesSource,
    at: Option<String>,
) -> Result<(String, Vec<FileChange>), vcs::Error> {
    let dir = Path::new(&source.dir);
    let at = match (&source.landed, at) {
        (Some(landed), _) => landed.clone(),
        (None, Some(at)) => at,
        (None, None) => vcs::state(dir)?,
    };
    let files = vcs::changes(dir, &source.base, &at)?;
    Ok((at, files))
}

/// How many files and lines `files` changed.
pub(super) fn totals(files: &[FileChange]) -> ChangeTotals {
    ChangeTotals {
        files: u32::try_from(files.len()).unwrap_or(u32::MAX),
        added: files.iter().filter_map(|f| f.lines).map(|l| l.0).sum(),
        removed: files.iter().filter_map(|f| f.lines).map(|l| l.1).sum(),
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
    let ChangesSource { dir, base, landed } = reading(&store).await?;
    let (at, after) = match more_of {
        Some(ChangesFrom { at, after }) if vcs::is_id(&at) => (Some(at), after),
        Some(ChangesFrom { at, .. }) => {
            return Err(Refusal::other(format!("{at:?} is no state of a workspace")));
        }
        None => (None, 0),
    };
    let source = ChangesSource {
        dir,
        base: base.clone(),
        landed,
    };
    let (at, files) = tokio::task::spawn_blocking(move || listed(&source, at))
        .await
        .map_err(|e| Refusal::other(e.to_string()))?
        .map_err(|e| Refusal::other(format!("its changes cannot be read: {e}")))?;
    let total = totals(&files);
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
