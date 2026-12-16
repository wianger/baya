//! The host's parallel runs in `runs.db`: what each run asked for and what
//! became of its members. Not derived from anything: a run's members that
//! never started have no session log to tell of them. Only collied opens
//! it.

use std::future::Future;
use std::path::Path;

use core_ports::{PortError, PortResult};
use core_schema::hex::hex;
use core_schema::ids::{PromptId, RunId};
use core_schema::run::Run;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::db::{Db, configure, sql};
use crate::layout::{Mismatch, OpenError, StoreRoot};

/// Layout version of `runs.db`.
pub const RUNS_DB_VERSION: i32 = 2;

const SCHEMA: &str = "
CREATE TABLE info (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    runs_hash BLOB NOT NULL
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
";

/// A run, with the fingerprint of the request that made it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptRun {
    pub run: Run,
    pub fingerprint: [u8; 32],
    /// The prompt each member is given, by ordinal: chosen with the run,
    /// so whether a member got it is read from its log by its ID.
    pub prompts: Vec<PromptId>,
}

/// collied's runs in `runs.db`.
#[derive(Debug)]
pub struct SqliteRunStore {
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
    if version != RUNS_DB_VERSION {
        return Err(OpenError::VersionMismatch {
            path: path.to_owned(),
            found: format!("layout {version}"),
            expected: format!("layout {RUNS_DB_VERSION}"),
        });
    }
    let runs_hash: Vec<u8> = conn
        .query_row("SELECT runs_hash FROM info WHERE id = 0", [], |r| r.get(0))
        .map_err(&err)?;
    if runs_hash != core_schema::RUNS_HASH {
        return Err(OpenError::VersionMismatch {
            path: path.to_owned(),
            found: format!("runs {}", hex(&runs_hash)),
            expected: format!("runs {}", hex(&core_schema::RUNS_HASH)),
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

impl SqliteRunStore {
    /// Opens the runs, creating the file when there is none. One from
    /// another build is refused: `collie reset-store` deletes it.
    ///
    /// # Errors
    /// The file is from another build, or cannot be created or opened.
    pub fn open(root: &StoreRoot) -> Result<Self, OpenError> {
        let path = root.runs_path();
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
                "INSERT INTO info (id, runs_hash) VALUES (0, ?1)",
                [&core_schema::RUNS_HASH[..]],
            )
            .map_err(&err)?;
            tx.pragma_update(None, "user_version", RUNS_DB_VERSION)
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
}
