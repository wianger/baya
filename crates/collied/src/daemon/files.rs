//! A session's files as a picker finds them (polish G-4): the best matches
//! of a query across its roots, off the daemon's loop. One listing per root
//! is kept until a turn of the session ends, when its files may have
//! changed.

use std::path::PathBuf;

use core_ports::WorkerIpc;
use core_schema::collab::Workspace;
use core_schema::control::{FileHit, FilesFound, MOST_FILES, Refusal, Refused, Reply};
use core_schema::ids::SessionId;

use super::{Daemon, Msg};

/// Where a session works, its workspace first.
pub(super) fn roots(workspace: &Workspace) -> Vec<PathBuf> {
    std::iter::once(&workspace.path)
        .chain(&workspace.dirs)
        .map(PathBuf::from)
        .collect()
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    /// Answers with the session's files that best match `query`.
    pub(super) fn files(
        &self,
        (peer, id): (u64, u32),
        session: SessionId,
        query: String,
        limit: u16,
    ) {
        let Some(member) = self.members.get(&session) else {
            self.reply(
                peer,
                id,
                Reply::Refused(Refusal::new(Refused::NoSuchSession, "no such session")),
            );
            return;
        };
        let roots = roots(&member.workspace);
        let (finder, msgs) = (self.finder.clone(), self.msgs.clone());
        tokio::spawn(async move {
            let limit = usize::from(limit.min(MOST_FILES));
            let found = tokio::task::spawn_blocking(move || {
                let found = finder.find(&roots, &query, limit);
                (host_files::labels(&roots), found)
            })
            .await;
            let reply = match found {
                Ok((labels, found)) => Reply::Files(FilesFound {
                    roots: labels,
                    hits: found
                        .hits
                        .into_iter()
                        .filter_map(|h| {
                            Some(FileHit {
                                root: u8::try_from(h.root).ok()?,
                                path: h.path,
                                dir: h.dir,
                                matched: h
                                    .positions
                                    .into_iter()
                                    .filter_map(|p| u32::try_from(p).ok())
                                    .collect(),
                            })
                        })
                        .collect(),
                    complete: found.complete,
                }),
                Err(e) => Reply::Refused(Refusal::other(format!("finding files failed: {e}"))),
            };
            let _ = msgs.send(Msg::Replied { peer, id, reply });
        });
    }

    /// The session's files may have changed: its roots are listed afresh.
    pub(super) fn files_changed(&self, session: SessionId) {
        if let Some(member) = self.members.get(&session) {
            for root in roots(&member.workspace) {
                self.finder.forget(&root);
            }
        }
    }
}
