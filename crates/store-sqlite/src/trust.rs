//! `host_trust.db` (design §3): the host's authoritative trust state,
//! written only by cockpitd and never rebuilt. A file from another build
//! is refused rather than recreated: losing it loses the host's identity.

use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior};

use crate::db::configure;
use crate::layout::{OpenError, StoreRoot};

/// Layout version of `host_trust.db`.
pub const HOST_TRUST_DB_VERSION: i32 = 1;

const SCHEMA: &str = "
-- The host's Ed25519 secret key: its device and iroh node identity.
CREATE TABLE identity (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    secret_key BLOB NOT NULL CHECK (length(secret_key) = 32)
) STRICT;
";

#[derive(Debug)]
pub struct HostTrust {
    conn: Connection,
}

impl HostTrust {
    /// Opens the host's trust store, creating it the first time with
    /// `new_secret()` as the host's key. The file is readable by its owner
    /// only on Unix; on Windows it inherits the data directory's ACL,
    /// private to the user under their profile.
    ///
    /// # Errors
    /// The file cannot be created or opened, or is from another build.
    pub fn open(
        root: &StoreRoot,
        new_secret: impl FnOnce() -> [u8; 32],
    ) -> Result<Self, OpenError> {
        let path = root.trust_path();
        let err = |source| OpenError::Sqlite {
            path: path.clone(),
            source,
        };
        fs::create_dir_all(root.path()).map_err(|source| OpenError::Io {
            path: root.path().to_owned(),
            source,
        })?;
        create_private(&path).map_err(|source| OpenError::Io {
            path: path.clone(),
            source,
        })?;
        let mut conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(err)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(err)?;
        configure(&conn, false).map_err(err)?;
        let version: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(err)?;
        match version {
            0 => {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(err)?;
                tx.execute_batch(SCHEMA).map_err(err)?;
                tx.execute(
                    "INSERT INTO identity (id, secret_key) VALUES (0, ?1)",
                    [&new_secret()[..]],
                )
                .map_err(err)?;
                tx.pragma_update(None, "user_version", HOST_TRUST_DB_VERSION)
                    .map_err(err)?;
                tx.commit().map_err(err)?;
            }
            HOST_TRUST_DB_VERSION => {}
            found => {
                return Err(OpenError::VersionMismatch {
                    path,
                    found: format!("layout {found}"),
                    expected: format!("layout {HOST_TRUST_DB_VERSION}"),
                });
            }
        }
        Ok(Self { conn })
    }

    /// The host's secret key.
    ///
    /// # Errors
    /// The store is unreadable or holds no key.
    pub fn secret_key(&self) -> Result<[u8; 32], rusqlite::Error> {
        let key: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT secret_key FROM identity WHERE id = 0", [], |r| {
                r.get(0)
            })
            .optional()?;
        key.and_then(|k| k.try_into().ok())
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }
}

/// Creates the file if it is missing, owner-only on Unix, before SQLite
/// opens it (SQLite gives its `-wal` and `-shm` files the same mode).
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path).map(drop)
}
