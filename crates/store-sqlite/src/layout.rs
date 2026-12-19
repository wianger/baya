use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use std::io::Write as _;

use core_schema::ids::{BlobHash, DeviceId, SessionId};

/// The host's data directory:
///
/// ```text
/// <root>/sessions/<session id hex>.db   one per session, its worker writes
/// <root>/index.db                       collied's derived index
/// <root>/records.db                     collied's runs and shell cleanups
/// <root>/blobs/<2 hex>/<62 hex>         zstd blobs named by BLAKE3
/// <root>/blobs/tmp/                     blobs being written
/// <root>/host                           the host's Tailnet ID, once known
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
         run `collie reset-store`",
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
    /// A log made with its first events refused them.
    #[error("{}: its first events were refused: {reason}", .path.display())]
    Refused { path: PathBuf, reason: String },
}

/// How a store differs from what this build writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub found: String,
    pub expected: String,
}

/// A session log another build wrote: the host's only authoritative
/// store, so deleting it deletes the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stale {
    pub session: SessionId,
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

/// Creates the file if it is missing, owner-only on Unix, before SQLite
/// opens it (SQLite gives its `-wal` and `-shm` files the same mode).
pub(crate) fn create_private(path: &Path) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path).map(drop)
}

/// Creates a directory and any missing parents, each owner-only on Unix
/// (existing ones are left as they are).
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Makes the data directory owner-only on Unix, however it was made: its
/// sessions, prompts, diffs and blobs are the user's alone. (On Windows the
/// user's profile already is.)
pub(crate) fn make_private(dir: &Path) -> io::Result<()> {
    create_private_dir(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Opens a new file for writing, owner-only on Unix; fails if it exists.
pub(crate) fn create_new_private(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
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
        self.remove_session_log(id)?;
        self.remove_session_sidecars(id)
    }

    /// Deletes a session's log alone, leaving its write-ahead files: the
    /// step a deletion commits at. Missing is no error. Nothing may have
    /// the log open.
    ///
    /// # Errors
    /// It exists and cannot be removed.
    pub fn remove_session_log(&self, id: SessionId) -> Result<(), OpenError> {
        let path = self.session_path(id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(OpenError::Io { path, source }),
        }
    }

    /// Deletes what is left of a session's log once it went: its
    /// write-ahead files. Missing files are no error.
    ///
    /// # Errors
    /// One exists and cannot be removed.
    pub fn remove_session_sidecars(&self, id: SessionId) -> Result<(), OpenError> {
        let path = self.session_path(id);
        for suffix in ["-wal", "-shm"] {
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

    /// The session logs another build wrote, which this build refuses to
    /// open. Reads only.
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
                    session: id,
                    path,
                    mismatch,
                });
            }
        }
        Ok(stale)
    }

    #[must_use]
    pub fn index_path(&self) -> PathBuf {
        self.root.join("index.db")
    }

    #[must_use]
    pub fn records_path(&self) -> PathBuf {
        self.root.join("records.db")
    }

    /// Whether `records.db` is from another build; `None` when it is this
    /// build's, or there is none.
    ///
    /// # Errors
    /// It cannot be read at all.
    pub fn stale_records(&self) -> Result<Option<Mismatch>, OpenError> {
        crate::records::probe(&self.records_path())
    }

    /// Deletes `records.db` with its write-ahead files. Nothing may have it
    /// open.
    ///
    /// # Errors
    /// A file exists and cannot be removed.
    pub fn remove_records(&self) -> Result<(), OpenError> {
        remove_db(&self.records_path())
    }

    #[must_use]
    pub fn host_path(&self) -> PathBuf {
        self.root.join("host")
    }

    /// The host's ID, if it was ever on the Tailnet: collied learns it
    /// there, and everything on the host that acts as the host uses it.
    ///
    /// # Errors
    /// The file cannot be read, or holds no valid ID.
    pub fn host(&self) -> Result<Option<DeviceId>, OpenError> {
        let path = self.host_path();
        match fs::read_to_string(&path) {
            Ok(text) => DeviceId::new(text.trim())
                .map(Some)
                .map_err(|e| OpenError::Corrupt {
                    path,
                    reason: e.to_string(),
                }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(OpenError::Io { path, source }),
        }
    }

    /// Keeps the host's ID, replacing the file whole.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn keep_host(&self, host: DeviceId) -> Result<(), OpenError> {
        let path = self.host_path();
        let temp = self.root.join("host.new");
        let written = make_private(&self.root)
            .and_then(|()| {
                // A crash may have left it; it is replaced whole.
                let _ = fs::remove_file(&temp);
                create_new_private(&temp)
            })
            .and_then(|mut file| {
                writeln!(file, "{host}")?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&temp, &path));
        written.map_err(|source| OpenError::Io { path, source })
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

    /// Files of the sessions directory that are no log: a log's draft
    /// (and its own write-ahead files), or write-ahead files of a log no
    /// longer there. A draft is built only by a process holding its
    /// session, so those of a session nothing holds were left by a crash.
    /// Reads only.
    ///
    /// # Errors
    /// The directory cannot be read.
    pub fn leftovers(&self) -> io::Result<Vec<(SessionId, PathBuf)>> {
        let dir = self.sessions_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut left = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some((stem, rest)) = name.to_str().and_then(|n| n.split_once(".db")) else {
                continue;
            };
            let Some(session) = unhex::<16>(stem).map(SessionId) else {
                continue;
            };
            let leftover = rest.starts_with(".draft-")
                || (["-wal", "-shm", "-journal"].contains(&rest)
                    && !self.session_path(session).exists());
            if leftover {
                left.push((session, entry.path()));
            }
        }
        left.sort();
        Ok(left)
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
