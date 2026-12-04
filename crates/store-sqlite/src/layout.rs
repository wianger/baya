use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use core_schema::ids::{BlobHash, SessionId};

/// The host's data directory:
///
/// ```text
/// <root>/sessions/<session id hex>.db   one per session, its worker writes
/// <root>/index.db                       cockpitd's derived index
/// <root>/blobs/<2 hex>/<62 hex>         zstd blobs named by BLAKE3
/// <root>/blobs/tmp/                     blobs being written
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreRoot {
    root: PathBuf,
}

/// Why a store could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error(
        "{} was written by another build ({found}; this build uses {expected}); \
         run `cockpit reset-store`",
        .path.display()
    )]
    VersionMismatch {
        path: PathBuf,
        found: String,
        expected: String,
    },
    #[error("{} already exists", .0.display())]
    Exists(PathBuf),
    #[error("{} does not exist", .0.display())]
    Missing(PathBuf),
    #[error("{} is corrupt: {reason}", .path.display())]
    Corrupt { path: PathBuf, reason: String },
    #[error("{}: {source}", .path.display())]
    Sqlite {
        path: PathBuf,
        source: rusqlite::Error,
    },
    #[error("{}: {source}", .path.display())]
    Io { path: PathBuf, source: io::Error },
}

/// How a store differs from what this build writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub found: String,
    pub expected: String,
}

/// Which authoritative store is stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleStore {
    /// A session's log, and with it the session.
    Session(SessionId),
    /// The clients' push registrations: they register again on their
    /// next link.
    Push,
}

/// An authoritative store another build wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stale {
    pub store: StaleStore,
    pub path: PathBuf,
    pub mismatch: Mismatch,
}

impl Stale {
    /// Deletes the store with its write-ahead files, the database first.
    /// Nothing may have it open.
    ///
    /// # Errors
    /// A file exists and cannot be removed.
    pub fn remove(&self) -> Result<(), OpenError> {
        remove_db(&self.path)
    }
}

/// Deletes a database and its write-ahead files, the database first, so a
/// crash part way leaves nothing that looks whole. Missing files are no error.
pub(crate) fn remove_db(path: &Path) -> Result<(), OpenError> {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        let file = PathBuf::from(file);
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(OpenError::Io { path: file, source }),
        }
    }
    Ok(())
}

impl StoreRoot {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    #[must_use]
    pub fn session_path(&self, id: SessionId) -> PathBuf {
        self.sessions_dir().join(format!("{}.db", hex(&id.0)))
    }

    /// Deletes a session's log and its write-ahead files: the database
    /// goes first, so a crash part way leaves no log to list.
    /// Missing files are no error. Nothing may have the log open.
    ///
    /// # Errors
    /// A file exists and cannot be removed.
    pub fn remove_session(&self, id: SessionId) -> Result<(), OpenError> {
        remove_db(&self.session_path(id))
    }

    /// The authoritative stores another build wrote, which this build
    /// refuses to open: session logs and `host_push.db`. Reads only.
    ///
    /// # Errors
    /// A store cannot be read at all, or is not what its name says.
    pub fn stale_stores(&self) -> Result<Vec<Stale>, OpenError> {
        let mut stale = Vec::new();
        let ids = self.session_ids().map_err(|source| OpenError::Io {
            path: self.sessions_dir(),
            source,
        })?;
        for id in ids {
            let path = self.session_path(id);
            if let Some(mismatch) = crate::events::probe(&path)? {
                stale.push(Stale {
                    store: StaleStore::Session(id),
                    path,
                    mismatch,
                });
            }
        }
        if let Some(mismatch) = crate::push::HostPush::probe(self)? {
            stale.push(Stale {
                store: StaleStore::Push,
                path: self.push_path(),
                mismatch,
            });
        }
        Ok(stale)
    }

    #[must_use]
    pub fn index_path(&self) -> PathBuf {
        self.root.join("index.db")
    }

    /// The host's authoritative push registrations.
    #[must_use]
    pub fn push_path(&self) -> PathBuf {
        self.root.join("host_push.db")
    }

    #[must_use]
    pub fn blobs_dir(&self) -> PathBuf {
        self.root.join("blobs")
    }

    /// Where [`FileBlobStore`](crate::FileBlobStore) on
    /// [`blobs_dir`](Self::blobs_dir) keeps a blob.
    #[must_use]
    pub fn blob_path(&self, hash: BlobHash) -> PathBuf {
        blob_path(&self.blobs_dir(), hash)
    }

    /// Every session that has a log, in ID order. Other files are ignored.
    ///
    /// # Errors
    /// The sessions directory cannot be read.
    pub fn session_ids(&self) -> io::Result<Vec<SessionId>> {
        let dir = self.sessions_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".db")) else {
                continue;
            };
            if let Some(bytes) = unhex::<16>(stem) {
                ids.push(SessionId(bytes));
            }
        }
        ids.sort();
        Ok(ids)
    }
}

pub(crate) use core_schema::hex::{hex, unhex};

pub(crate) fn blob_path(blobs: &Path, hash: BlobHash) -> PathBuf {
    let name = hex(&hash.0);
    blobs.join(&name[..2]).join(&name[2..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_listing_ignores_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoreRoot::new(dir.path());
        assert_eq!(root.session_ids().unwrap(), Vec::new());
        fs::create_dir_all(root.sessions_dir()).unwrap();
        let id = SessionId([0xab; 16]);
        for path in [
            root.session_path(id),
            root.session_path(id).with_extension("db-wal"),
            root.sessions_dir().join("notes.txt"),
            root.sessions_dir()
                .join("ABABABABABABABABABABABABABABABAB.db"),
        ] {
            fs::write(path, b"").unwrap();
        }
        assert_eq!(root.session_ids().unwrap(), vec![id]);
    }

    #[test]
    fn a_removed_session_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = StoreRoot::new(dir.path());
        fs::create_dir_all(root.sessions_dir()).unwrap();
        let (gone, kept) = (SessionId([1; 16]), SessionId([2; 16]));
        for id in [gone, kept] {
            for suffix in ["", "-wal", "-shm"] {
                fs::write(format!("{}{suffix}", root.session_path(id).display()), b"").unwrap();
            }
        }
        root.remove_session(gone).unwrap();
        // Again: nothing left to remove is no error.
        root.remove_session(gone).unwrap();
        assert_eq!(root.session_ids().unwrap(), vec![kept]);
        assert_eq!(fs::read_dir(root.sessions_dir()).unwrap().count(), 3);
    }
}
