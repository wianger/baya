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

    #[must_use]
    pub fn index_path(&self) -> PathBuf {
        self.root.join("index.db")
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

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Parses exactly `2 * N` lowercase hex digits.
pub(crate) fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digits = text.as_bytes();
    if digits.len() != 2 * N {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0; N];
    for (byte, pair) in out.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(out)
}

pub(crate) fn blob_path(blobs: &Path, hash: BlobHash) -> PathBuf {
    let name = hex(&hash.0);
    blobs.join(&name[..2]).join(&name[2..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_and_rejects_noise() {
        let bytes = [0x00, 0x9f, 0xa0, 0xff];
        assert_eq!(hex(&bytes), "009fa0ff");
        assert_eq!(unhex::<4>("009fa0ff"), Some(bytes));
        assert_eq!(unhex::<4>("009FA0FF"), None, "lowercase only");
        assert_eq!(unhex::<4>("009fa0f"), None);
        assert_eq!(unhex::<4>("009fa0fg"), None);
    }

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
}
