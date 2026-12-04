//! The phone's three stores (design §3), independent of each other, each
//! with its own layout version:
//!
//! - [`PhoneHosts`] (`hosts.db`): the addresses the user added, the hosts
//!   the Tailnet's hosts told about, and the phone's push key. Authoritative:
//!   a file from another build is refused.
//! - [`Mirror`] (`mirror.db`): each session's events as the phone last
//!   synced them, by `(host, session)`. Derived: a file from another build,
//!   or written under another wire schema, is deleted and synced again.
//! - [`PushDedup`] (`push_dedup.db`): the approval pushes already shown, until
//!   they expire. Derived too: losing it shows a push twice at worst.
//!
//! The phone's stores are small and touched by one process: plain
//! connections, called synchronously.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use core_schema::codec;
use core_schema::control::{KnownPeer, PeerRole};
use core_schema::event::Persisted;
use core_schema::ids::{DeviceId, RequestId, Seq, SessionId, UnixMillis};
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior, params};

use crate::db::configure;
use crate::layout::OpenError;

/// Layout version of `hosts.db`.
pub const HOSTS_DB_VERSION: i32 = 1;
/// Layout version of `mirror.db`.
pub const MIRROR_DB_VERSION: i32 = 1;
/// Layout version of `push_dedup.db`.
pub const PUSH_DEDUP_DB_VERSION: i32 = 1;

const HOSTS_SCHEMA: &str = "
CREATE TABLE seed (
    address TEXT PRIMARY KEY,
    added_at INTEGER NOT NULL
) STRICT;
CREATE TABLE host (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    -- One address a line.
    addrs TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('host', 'relay')),
    seen_at INTEGER NOT NULL
) STRICT;
CREATE TABLE push_key (
    only INTEGER PRIMARY KEY CHECK (only = 1),
    secret BLOB NOT NULL CHECK (length(secret) = 32),
    kid BLOB NOT NULL CHECK (length(kid) = 8)
) STRICT;
";

const MIRROR_SCHEMA: &str = "
CREATE TABLE meta (
    only INTEGER PRIMARY KEY CHECK (only = 1),
    schema_hash BLOB NOT NULL
) STRICT;
CREATE TABLE event (
    host_id TEXT NOT NULL,
    session_id BLOB NOT NULL,
    key BLOB NOT NULL,
    updated_seq INTEGER NOT NULL,
    body BLOB NOT NULL,
    PRIMARY KEY (host_id, session_id, key)
) STRICT, WITHOUT ROWID;
CREATE INDEX event_seq ON event (host_id, session_id, updated_seq);
";

const DEDUP_SCHEMA: &str = "
CREATE TABLE seen (
    host_id TEXT NOT NULL,
    request_id BLOB NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (host_id, request_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX seen_expiry ON seen (expires_at);
";

/// What to do with a file from another build.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mismatch {
    Refuse,
    Recreate,
}

/// Opens `path` at layout `version`, creating it with `schema` the first
/// time. Owner-only on Unix.
fn open_versioned(
    path: &Path,
    schema: &str,
    version: i32,
    mismatch: Mismatch,
) -> Result<Connection, OpenError> {
    let err = |source| OpenError::Sqlite {
        path: path.to_owned(),
        source,
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|source| OpenError::Io {
            path: dir.to_owned(),
            source,
        })?;
    }
    crate::push::create_private(path).map_err(|source| OpenError::Io {
        path: path.to_owned(),
        source,
    })?;
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(err)?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(err)?;
    configure(&conn, false).map_err(err)?;
    let found: i32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(err)?;
    if found == version {
        return Ok(conn);
    }
    if found != 0 {
        if mismatch == Mismatch::Refuse {
            return Err(OpenError::VersionMismatch {
                path: path.to_owned(),
                found: format!("layout {found}"),
                expected: format!("layout {version}"),
            });
        }
        drop(conn);
        remove(path)?;
        return open_versioned(path, schema, version, Mismatch::Refuse);
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    tx.execute_batch(schema).map_err(err)?;
    tx.pragma_update(None, "user_version", version)
        .map_err(err)?;
    tx.commit().map_err(err)?;
    Ok(conn)
}

/// Deletes a database and its journal files.
fn remove(path: &Path) -> Result<(), OpenError> {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        let file = PathBuf::from(file);
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(OpenError::Io { path: file, source }),
        }
    }
    Ok(())
}

fn millis(ms: UnixMillis) -> rusqlite::Result<i64> {
    i64::try_from(ms.0).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn seq(seq: Seq) -> rusqlite::Result<i64> {
    i64::try_from(seq.0).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn conversion(column: usize, why: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        column,
        rusqlite::types::Type::Blob,
        why.to_string().into(),
    )
}

// ---------------------------------------------------------------- hosts.db

/// The phone's push key: an X25519 secret and the ID hosts seal to.
#[derive(Clone, PartialEq, Eq)]
pub struct PushKey {
    pub secret: [u8; 32],
    pub kid: [u8; 8],
}

impl std::fmt::Debug for PushKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushKey")
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}

/// `hosts.db`.
#[derive(Debug)]
pub struct PhoneHosts {
    conn: Connection,
}

impl PhoneHosts {
    /// Opens `path`, creating it the first time.
    ///
    /// # Errors
    /// The file cannot be created or opened, or is from another build.
    pub fn open(path: &Path) -> Result<Self, OpenError> {
        open_versioned(path, HOSTS_SCHEMA, HOSTS_DB_VERSION, Mismatch::Refuse)
            .map(|conn| Self { conn })
    }

    /// The addresses the user added, oldest first.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn seeds(&self) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT address FROM seed ORDER BY added_at, address")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }

    /// Adds an address; adding it again changes nothing.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn add_seed(&mut self, address: &str, now: UnixMillis) -> rusqlite::Result<()> {
        self.conn
            .execute(
                "INSERT INTO seed (address, added_at) VALUES (?1, ?2)
                 ON CONFLICT (address) DO NOTHING",
                params![address, millis(now)?],
            )
            .map(drop)
    }

    /// Forgets an address; true if it was there.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn remove_seed(&mut self, address: &str) -> rusqlite::Result<bool> {
        self.conn
            .execute("DELETE FROM seed WHERE address = ?1", [address])
            .map(|n| n > 0)
    }

    /// The hosts and relays hosts told about, by ID.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn hosts(&self) -> rusqlite::Result<Vec<KnownPeer>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, label, addrs, role FROM host ORDER BY id")?;
        stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            Ok(KnownPeer {
                id: DeviceId::new(&id).map_err(|e| conversion(0, e))?,
                label: r.get(1)?,
                addrs: r.get::<_, String>(2)?.lines().map(str::to_owned).collect(),
                role: match r.get::<_, String>(3)?.as_str() {
                    "host" => PeerRole::Host,
                    _ => PeerRole::Relay,
                },
            })
        })?
        .collect()
    }

    /// Replaces what is known with a host's latest word on the Tailnet's
    /// hosts and relays; clients in it are left out.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn replace_hosts(&mut self, peers: &[KnownPeer], now: UnixMillis) -> rusqlite::Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM host", [])?;
        for peer in peers {
            let role = match peer.role {
                PeerRole::Host => "host",
                PeerRole::Relay => "relay",
                PeerRole::Client => continue,
            };
            tx.execute(
                "INSERT INTO host (id, label, addrs, role, seen_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    peer.id.as_str(),
                    peer.label,
                    peer.addrs.join("\n"),
                    role,
                    millis(now)?
                ],
            )?;
        }
        tx.commit()
    }

    /// The push key, made with `make` the first time.
    ///
    /// # Errors
    /// The store is unreadable or unwritable.
    pub fn push_key(&mut self, make: impl FnOnce() -> PushKey) -> rusqlite::Result<PushKey> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found = tx
            .query_row("SELECT secret, kid FROM push_key", [], |r| {
                let secret: Vec<u8> = r.get(0)?;
                let kid: Vec<u8> = r.get(1)?;
                Ok(PushKey {
                    secret: secret.try_into().map_err(|_| conversion(0, "length"))?,
                    kid: kid.try_into().map_err(|_| conversion(1, "length"))?,
                })
            })
            .optional()?;
        let key = if let Some(key) = found {
            key
        } else {
            let key = make();
            tx.execute(
                "INSERT INTO push_key (only, secret, kid) VALUES (1, ?1, ?2)",
                params![&key.secret[..], &key.kid[..]],
            )?;
            key
        };
        tx.commit()?;
        Ok(key)
    }
}

// ---------------------------------------------------------------- mirror.db

/// `mirror.db`.
#[derive(Debug)]
pub struct Mirror {
    conn: Connection,
}

impl Mirror {
    /// Opens `path`, starting over when it is from another build or
    /// another wire schema (`schema_hash`).
    ///
    /// # Errors
    /// The file cannot be created, opened or replaced.
    pub fn open(path: &Path, schema_hash: &[u8; 32]) -> Result<Self, OpenError> {
        let err = |source| OpenError::Sqlite {
            path: path.to_owned(),
            source,
        };
        let conn = open_versioned(path, MIRROR_SCHEMA, MIRROR_DB_VERSION, Mismatch::Recreate)?;
        let stored: Option<Vec<u8>> = conn
            .query_row("SELECT schema_hash FROM meta", [], |r| r.get(0))
            .optional()
            .map_err(err)?;
        match stored {
            Some(hash) if hash == schema_hash => Ok(Self { conn }),
            Some(_) => {
                drop(conn);
                remove(path)?;
                Self::open(path, schema_hash)
            }
            None => {
                conn.execute(
                    "INSERT INTO meta (only, schema_hash) VALUES (1, ?1)",
                    [&schema_hash[..]],
                )
                .map_err(err)?;
                Ok(Self { conn })
            }
        }
    }

    /// Folds `events` into `(host, session)`: per entity the version with
    /// the highest `updated_seq` stays, so a page applied twice, or out of
    /// order, changes nothing.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn apply(
        &mut self,
        host: DeviceId,
        session: SessionId,
        events: &[Persisted],
    ) -> rusqlite::Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO event (host_id, session_id, key, updated_seq, body)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (host_id, session_id, key) DO UPDATE
                 SET updated_seq = excluded.updated_seq, body = excluded.body
                 WHERE excluded.updated_seq > event.updated_seq",
            )?;
            for event in events {
                upsert.execute(params![
                    host.as_str(),
                    &session.0[..],
                    codec::encode(&event.event.key()),
                    seq(event.updated_seq)?,
                    codec::encode(event),
                ])?;
            }
        }
        tx.commit()
    }

    /// Every event of `(host, session)`, by `updated_seq`.
    ///
    /// # Errors
    /// The store is unreadable, or holds what does not decode.
    pub fn events(&self, host: DeviceId, session: SessionId) -> rusqlite::Result<Vec<Persisted>> {
        let mut stmt = self.conn.prepare(
            "SELECT body FROM event WHERE host_id = ?1 AND session_id = ?2
             ORDER BY updated_seq",
        )?;
        stmt.query_map(params![host.as_str(), &session.0[..]], |r| {
            let body: Vec<u8> = r.get(0)?;
            codec::decode(&body).map_err(|e| conversion(0, e))
        })?
        .collect()
    }

    /// The highest `updated_seq` held for `(host, session)`: where the next
    /// sync starts.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn max_seq(&self, host: DeviceId, session: SessionId) -> rusqlite::Result<Seq> {
        let max: Option<i64> = self.conn.query_row(
            "SELECT max(updated_seq) FROM event WHERE host_id = ?1 AND session_id = ?2",
            params![host.as_str(), &session.0[..]],
            |r| r.get(0),
        )?;
        Ok(Seq(max.map_or(0, |m| u64::try_from(m).unwrap_or(0))))
    }

    /// The sessions mirrored from `host`, with their highest `updated_seq`.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn sessions(&self, host: DeviceId) -> rusqlite::Result<BTreeMap<SessionId, Seq>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, max(updated_seq) FROM event WHERE host_id = ?1
             GROUP BY session_id",
        )?;
        stmt.query_map([host.as_str()], |r| {
            let id: Vec<u8> = r.get(0)?;
            let max: i64 = r.get(1)?;
            Ok((
                SessionId(id.try_into().map_err(|_| conversion(0, "length"))?),
                Seq(u64::try_from(max).unwrap_or(0)),
            ))
        })?
        .collect()
    }

    /// Forgets `(host, session)`.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn forget(&mut self, host: DeviceId, session: SessionId) -> rusqlite::Result<()> {
        self.conn
            .execute(
                "DELETE FROM event WHERE host_id = ?1 AND session_id = ?2",
                params![host.as_str(), &session.0[..]],
            )
            .map(drop)
    }
}

// ---------------------------------------------------------------- push_dedup.db

/// `push_dedup.db`.
#[derive(Debug)]
pub struct PushDedup {
    conn: Connection,
}

impl PushDedup {
    /// Opens `path`, starting over when it is from another build.
    ///
    /// # Errors
    /// The file cannot be created, opened or replaced.
    pub fn open(path: &Path) -> Result<Self, OpenError> {
        open_versioned(
            path,
            DEDUP_SCHEMA,
            PUSH_DEDUP_DB_VERSION,
            Mismatch::Recreate,
        )
        .map(|conn| Self { conn })
    }

    /// Whether this is the first time `host`'s request `request` is seen,
    /// remembering it until `expires_at`. What expired by `now` is
    /// forgotten first.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn first_time(
        &mut self,
        host: DeviceId,
        request: RequestId,
        expires_at: UnixMillis,
        now: UnixMillis,
    ) -> rusqlite::Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM seen WHERE expires_at <= ?1", [millis(now)?])?;
        let added = tx.execute(
            "INSERT INTO seen (host_id, request_id, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (host_id, request_id) DO NOTHING",
            params![host.as_str(), &request.0[..], millis(expires_at)?],
        )?;
        tx.commit()?;
        Ok(added > 0)
    }
}

#[cfg(test)]
mod tests;
