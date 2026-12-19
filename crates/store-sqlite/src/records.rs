//! What collied keeps that nothing derives, in `records.db`: its parallel
//! runs (what each asked for and what became of its members: members that
//! never started have no session log to tell of them), deleted sessions'
//! shell cleanups (written before the session goes, so a host that stops
//! meanwhile knows what it was asked to do), and its deletions (each
//! intended before the session's log goes, and kept for good once it went,
//! so that no session is ever made again under a deleted one's ID). Only
//! collied opens it.

use std::future::Future;
use std::path::Path;

use core_ports::{PortError, PortResult};
use core_schema::cleanup::KeptCleanup;
use core_schema::hex::hex;
use core_schema::ids::{PromptId, RunId, SessionId};
use core_schema::run::Run;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::db::{Db, configure, sql};
use crate::layout::{Mismatch, OpenError, StoreRoot};

/// Layout version of `records.db`.
pub const RECORDS_DB_VERSION: i32 = 4;

const SCHEMA: &str = "
CREATE TABLE info (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    records_hash BLOB NOT NULL
) STRICT;
-- One row per run: the run as postcard, the fingerprint of the request
-- that made it, so a request asked again is told from another one, and the
-- IDs of the prompts its members are given, 16 bytes each, in order.
CREATE TABLE runs (
    id BLOB PRIMARY KEY CHECK (length(id) = 16),
    fingerprint BLOB NOT NULL CHECK (length(fingerprint) = 32),
    record BLOB NOT NULL,
    prompts BLOB NOT NULL CHECK (length(prompts) % 16 = 0)
) STRICT, WITHOUT ROWID;
-- One row per deleted session whose companion shells are being, or were,
-- seen to: the cleanup as postcard.
CREATE TABLE cleanups (
    session BLOB PRIMARY KEY CHECK (length(session) = 16),
    record BLOB NOT NULL
) STRICT, WITHOUT ROWID;
-- One row per session being deleted (committed 0: its log may still be
-- there) or deleted (1: its log went; kept for good, a tombstone).
CREATE TABLE deletions (
    session BLOB PRIMARY KEY CHECK (length(session) = 16),
    committed INTEGER NOT NULL CHECK (committed IN (0, 1))
) STRICT, WITHOUT ROWID;
";

/// Where deleting a session is, as `records.db` keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deletion {
    /// Intended: its log may or may not have gone yet.
    Intended,
    /// Its log went: the ID is never used again.
    Committed,
}

/// A run, with the fingerprint of the request that made it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptRun {
    pub run: Run,
    pub fingerprint: [u8; 32],
    /// The prompt each member is given, by ordinal: chosen with the run,
    /// so whether a member got it is read from its log by its ID.
    pub prompts: Vec<PromptId>,
}

/// collied's records in `records.db`.
#[derive(Debug)]
pub struct SqliteRecords {
    db: Db,
}

fn sqlite_err(path: &Path) -> impl Fn(rusqlite::Error) -> OpenError + '_ {
    move |source| OpenError::Sqlite {
        path: path.to_owned(),
        source,
    }
}

/// Refuses a file another build wrote.
fn check_build(conn: &Connection, path: &Path) -> Result<(), OpenError> {
    let err = sqlite_err(path);
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(&err)?;
    if version != RECORDS_DB_VERSION {
        return Err(OpenError::VersionMismatch {
            path: path.to_owned(),
            found: format!("layout {version}"),
            expected: format!("layout {RECORDS_DB_VERSION}"),
        });
    }
    let records_hash: Vec<u8> = conn
        .query_row("SELECT records_hash FROM info WHERE id = 0", [], |r| {
            r.get(0)
        })
        .map_err(&err)?;
    if records_hash != core_schema::RECORDS_HASH {
        return Err(OpenError::VersionMismatch {
            path: path.to_owned(),
            found: format!("runs {}", hex(&records_hash)),
            expected: format!("runs {}", hex(&core_schema::RECORDS_HASH)),
        });
    }
    Ok(())
}

/// Whether the runs at `path` are from another build, opening the file
/// read-only and changing nothing; `None` too when there is none.
///
/// # Errors
/// It cannot be read, or is not a runs file.
pub(crate) fn probe(path: &Path) -> Result<Option<Mismatch>, OpenError> {
    if !path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sqlite_err(path))?;
    match check_build(&conn, path) {
        Ok(()) => Ok(None),
        Err(OpenError::VersionMismatch {
            found, expected, ..
        }) => Ok(Some(Mismatch { found, expected })),
        Err(e) => Err(e),
    }
}

impl SqliteRecords {
    /// Opens the runs, creating the file when there is none. One from
    /// another build is refused: `collie reset-store` deletes it.
    ///
    /// # Errors
    /// The file is from another build, or cannot be created or opened.
    pub fn open(root: &StoreRoot) -> Result<Self, OpenError> {
        let path = root.records_path();
        let err = sqlite_err(&path);
        crate::layout::make_private(root.path()).map_err(|source| OpenError::Io {
            path: root.path().to_owned(),
            source,
        })?;
        crate::layout::create_private(&path).map_err(|source| OpenError::Io {
            path: path.clone(),
            source,
        })?;
        let mut conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(&err)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(&err)?;
        configure(&conn, false).map_err(&err)?;
        let version: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(&err)?;
        if version == 0 {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(&err)?;
            tx.execute_batch(SCHEMA).map_err(&err)?;
            tx.execute(
                "INSERT INTO info (id, records_hash) VALUES (0, ?1)",
                [&core_schema::RECORDS_HASH[..]],
            )
            .map_err(&err)?;
            tx.pragma_update(None, "user_version", RECORDS_DB_VERSION)
                .map_err(&err)?;
            tx.commit().map_err(&err)?;
        }
        check_build(&conn, &path)?;
        let db = Db::spawn("runs", conn).map_err(|source| OpenError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(Self { db })
    }

    /// Every run kept, oldest first.
    pub fn all(&self) -> impl Future<Output = PortResult<Vec<KeptRun>>> + Send + 'static {
        self.db.call(|conn| {
            let mut statement = conn
                .prepare("SELECT fingerprint, record, prompts FROM runs")
                .map_err(sql)?;
            let rows = statement
                .query_map([], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                })
                .map_err(sql)?;
            let mut runs = Vec::new();
            for row in rows {
                let (fingerprint, record, prompts) = row.map_err(sql)?;
                let corrupt = |what: &str| PortError::Corrupt(format!("runs: {what}"));
                runs.push(KeptRun {
                    run: core_schema::codec::decode(&record).map_err(|_| corrupt("a record"))?,
                    fingerprint: fingerprint
                        .try_into()
                        .map_err(|_| corrupt("a fingerprint"))?,
                    prompts: prompts
                        .as_chunks::<16>()
                        .0
                        .iter()
                        .copied()
                        .map(PromptId)
                        .collect(),
                });
            }
            runs.sort_by_key(|k| (k.run.created_at, k.run.run));
            Ok(runs)
        })
    }

    /// Keeps `kept`, in place of what was kept of its run.
    pub fn put(&self, kept: KeptRun) -> impl Future<Output = PortResult<()>> + Send + 'static {
        self.db.call(move |conn| {
            conn.execute(
                "INSERT INTO runs (id, fingerprint, record, prompts) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (id) DO UPDATE SET
                     fingerprint = excluded.fingerprint, record = excluded.record,
                     prompts = excluded.prompts",
                rusqlite::params![
                    &kept.run.run.0[..],
                    &kept.fingerprint[..],
                    core_schema::codec::encode(&kept.run),
                    kept.prompts.iter().flat_map(|p| p.0).collect::<Vec<u8>>(),
                ],
            )
            .map_err(sql)?;
            Ok(())
        })
    }

    /// Forgets a run; one not kept is no error.
    pub fn remove(&self, run: RunId) -> impl Future<Output = PortResult<()>> + Send + 'static {
        self.db.call(move |conn| {
            conn.execute("DELETE FROM runs WHERE id = ?1", [&run.0[..]])
                .map_err(sql)?;
            Ok(())
        })
    }

    /// Every shell cleanup kept.
    pub fn cleanups(&self) -> impl Future<Output = PortResult<Vec<KeptCleanup>>> + Send + 'static {
        self.db.call(|conn| {
            let mut statement = conn.prepare("SELECT record FROM cleanups").map_err(sql)?;
            let rows = statement
                .query_map([], |r| r.get::<_, Vec<u8>>(0))
                .map_err(sql)?;
            let mut cleanups = Vec::new();
            for row in rows {
                let record = row.map_err(sql)?;
                cleanups.push(
                    core_schema::codec::decode(&record)
                        .map_err(|_| PortError::Corrupt("records: a cleanup".to_owned()))?,
                );
            }
            Ok(cleanups)
        })
    }

    /// Keeps `kept`, in place of what was kept of its session's cleanup.
    pub fn put_cleanup(
        &self,
        kept: KeptCleanup,
    ) -> impl Future<Output = PortResult<()>> + Send + 'static {
        self.db.call(move |conn| {
            conn.execute(
                "INSERT INTO cleanups (session, record) VALUES (?1, ?2)
                 ON CONFLICT (session) DO UPDATE SET record = excluded.record",
                rusqlite::params![&kept.session.0[..], core_schema::codec::encode(&kept)],
            )
            .map_err(sql)?;
            Ok(())
        })
    }

    /// Forgets `session`'s cleanup; one not kept is no error.
    pub fn remove_cleanup(
        &self,
        session: SessionId,
    ) -> impl Future<Output = PortResult<()>> + Send + 'static {
        self.db.call(move |conn| {
            conn.execute("DELETE FROM cleanups WHERE session = ?1", [&session.0[..]])
                .map_err(sql)?;
            Ok(())
        })
    }

    /// Every deletion kept, intended or committed.
    pub fn deletions(
        &self,
    ) -> impl Future<Output = PortResult<Vec<(SessionId, Deletion)>>> + Send + 'static {
        self.db.call(|conn| {
            let mut statement = conn
                .prepare("SELECT session, committed FROM deletions")
                .map_err(sql)?;
            let rows = statement
                .query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)))
                .map_err(sql)?;
            let mut deletions = Vec::new();
            for row in rows {
                let (session, committed) = row.map_err(sql)?;
                let session: [u8; 16] = session
                    .try_into()
                    .map_err(|_| PortError::Corrupt("records: a deletion".to_owned()))?;
                let state = if committed == 1 {
                    Deletion::Committed
                } else {
                    Deletion::Intended
                };
                deletions.push((SessionId(session), state));
            }
            Ok(deletions)
        })
    }

    /// Keeps that `session` is about to be deleted; one committed stays so.
    pub fn intend_deletion(
        &self,
        session: SessionId,
    ) -> impl Future<Output = PortResult<()>> + Send + 'static {
        self.db.call(move |conn| {
            conn.execute(
                "INSERT INTO deletions (session, committed) VALUES (?1, 0)
                 ON CONFLICT (session) DO NOTHING",
                [&session.0[..]],
            )
            .map_err(sql)?;
            Ok(())
        })
    }

    /// Keeps for good that `session`'s log went.
    pub fn commit_deletion(
        &self,
        session: SessionId,
    ) -> impl Future<Output = PortResult<()>> + Send + 'static {
        self.db.call(move |conn| {
            conn.execute(
                "INSERT INTO deletions (session, committed) VALUES (?1, 1)
                 ON CONFLICT (session) DO UPDATE SET committed = 1",
                [&session.0[..]],
            )
            .map_err(sql)?;
            Ok(())
        })
    }

    /// Forgets a deletion that did not happen; a committed one stays.
    pub fn cancel_deletion(
        &self,
        session: SessionId,
    ) -> impl Future<Output = PortResult<()>> + Send + 'static {
        self.db.call(move |conn| {
            conn.execute(
                "DELETE FROM deletions WHERE session = ?1 AND committed = 0",
                [&session.0[..]],
            )
            .map_err(sql)?;
            Ok(())
        })
    }
}
