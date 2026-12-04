//! `host_push.db` (design §3): the push registrations of the host's
//! clients, written only by cockpitd. Authoritative and never rebuilt, and
//! kept apart from the derived `index.db`, so rebuilding the index never
//! touches it. A file from another build is refused rather than recreated.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use core_schema::ids::{DeviceId, UnixMillis};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::db::configure;
use crate::layout::{Mismatch, OpenError, StoreRoot};

/// Layout version of `host_push.db`.
pub const HOST_PUSH_DB_VERSION: i32 = 1;

const SCHEMA: &str = "
CREATE TABLE push (
    device_id TEXT PRIMARY KEY,
    fcm_token TEXT NOT NULL,
    push_key BLOB NOT NULL CHECK (length(push_key) = 32),
    kid BLOB NOT NULL CHECK (length(kid) = 8),
    updated_at INTEGER NOT NULL
) STRICT;
";

/// A client's push registration (design §6).
#[derive(Clone, PartialEq, Eq)]
pub struct PushRegistration {
    pub device: DeviceId,
    /// The FCM token. Never logged: [`Debug`] leaves it out.
    pub token: String,
    /// The device's X25519 push key.
    pub push_key: [u8; 32],
    /// Identifies `push_key`.
    pub kid: [u8; 8],
    pub updated_at: UnixMillis,
}

impl std::fmt::Debug for PushRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushRegistration")
            .field("device", &self.device)
            .field("kid", &self.kid)
            .field("updated_at", &self.updated_at)
            .finish_non_exhaustive()
    }
}

fn fixed<const N: usize>(column: usize, bytes: Vec<u8>) -> rusqlite::Result<[u8; N]> {
    let len = bytes.len();
    bytes.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Blob,
            format!("{len} bytes, expected {N}").into(),
        )
    })
}

fn device(column: usize, text: &str) -> rusqlite::Result<DeviceId> {
    DeviceId::new(text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn millis(ms: UnixMillis) -> rusqlite::Result<i64> {
    i64::try_from(ms.0).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

#[derive(Debug)]
pub struct HostPush {
    conn: Connection,
}

impl HostPush {
    /// Opens the host's push registrations, creating the file the first
    /// time. The file is readable by its owner only on Unix; on Windows it
    /// inherits the data directory's ACL, private to the user under their
    /// profile.
    ///
    /// # Errors
    /// The file cannot be created or opened, or is from another build.
    pub fn open(root: &StoreRoot) -> Result<Self, OpenError> {
        let path = root.push_path();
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
                tx.pragma_update(None, "user_version", HOST_PUSH_DB_VERSION)
                    .map_err(err)?;
                tx.commit().map_err(err)?;
            }
            HOST_PUSH_DB_VERSION => {}
            found => {
                return Err(OpenError::VersionMismatch {
                    path,
                    found: format!("layout {found}"),
                    expected: format!("layout {HOST_PUSH_DB_VERSION}"),
                });
            }
        }
        Ok(Self { conn })
    }

    /// Whether `host_push.db` is from another build, read-only; `None`
    /// also when there is none yet.
    ///
    /// # Errors
    /// It exists but cannot be read.
    pub(crate) fn probe(root: &StoreRoot) -> Result<Option<Mismatch>, OpenError> {
        let path = root.push_path();
        if !path.exists() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|source| OpenError::Sqlite {
            path: path.clone(),
            source,
        })?;
        let found: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(|source| OpenError::Sqlite {
                path: path.clone(),
                source,
            })?;
        Ok(
            (found != 0 && found != HOST_PUSH_DB_VERSION).then(|| Mismatch {
                found: format!("layout {found}"),
                expected: format!("layout {HOST_PUSH_DB_VERSION}"),
            }),
        )
    }

    /// Every registration, by device.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn registrations(&self) -> rusqlite::Result<Vec<PushRegistration>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, fcm_token, push_key, kid, updated_at FROM push ORDER BY device_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PushRegistration {
                device: device(0, &r.get::<_, String>(0)?)?,
                token: r.get(1)?,
                push_key: fixed(2, r.get(2)?)?,
                kid: fixed(3, r.get(3)?)?,
                updated_at: UnixMillis(u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0)),
            })
        })?;
        rows.collect()
    }

    /// Registers a device for pushes, replacing its earlier registration.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn register(&mut self, registration: &PushRegistration) -> rusqlite::Result<()> {
        self.conn
            .execute(
                "INSERT INTO push (device_id, fcm_token, push_key, kid, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (device_id) DO UPDATE SET fcm_token = excluded.fcm_token,
                     push_key = excluded.push_key, kid = excluded.kid,
                     updated_at = excluded.updated_at",
                rusqlite::params![
                    registration.device.as_str(),
                    registration.token,
                    &registration.push_key[..],
                    &registration.kid[..],
                    millis(registration.updated_at)?,
                ],
            )
            .map(drop)
    }

    /// Drops `device`'s registration if it still uses `token`: a token the
    /// push service gave up on. A newer registration is kept.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn token_invalidated(&mut self, device: DeviceId, token: &str) -> rusqlite::Result<bool> {
        self.conn
            .execute(
                "DELETE FROM push WHERE device_id = ?1 AND fcm_token = ?2",
                rusqlite::params![device.as_str(), token],
            )
            .map(|n| n > 0)
    }

    /// Drops the registration of every device not in `members`: they left
    /// the network or lost their role. Returns the devices dropped.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn retain(&mut self, members: &BTreeSet<DeviceId>) -> rusqlite::Result<Vec<DeviceId>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut gone = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT device_id FROM push")?;
            for id in stmt.query_map([], |r| device(0, &r.get::<_, String>(0)?))? {
                let id = id?;
                if !members.contains(&id) {
                    gone.push(id);
                }
            }
        }
        for id in &gone {
            tx.execute("DELETE FROM push WHERE device_id = ?1", [id.as_str()])?;
        }
        tx.commit()?;
        Ok(gone)
    }
}

/// Creates the file if it is missing, owner-only on Unix, before SQLite
/// opens it (SQLite gives its `-wal` and `-shm` files the same mode).
pub(crate) fn create_private(path: &Path) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path).map(drop)
}
