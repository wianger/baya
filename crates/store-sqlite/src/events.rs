use std::fs;
use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use core_ports::{EventStore, LogPage, PortError, PortResult, SessionMeta, SessionOrigin};
use core_schema::codec;
use core_schema::event::{Event, EventKey, Persisted};
use core_schema::ids::{FenceEpoch, Seq, SessionId, TurnId, UnixMillis};
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior, params};

use crate::db::{Db, configure, from_sql, sql, to_sql};
use crate::layout::{Mismatch, OpenError, StoreRoot, hex};
use crate::lineage;

/// Layout version of a session file. Event bodies are postcard, so a file
/// is also tied to `EVENTS_HASH`, which it records; the wire is not its
/// concern.
pub const SESSION_DB_VERSION: i32 = 8;

/// The `info` table: the session's origin, written once.
fn info_schema() -> String {
    format!(
        "CREATE TABLE info (
            id INTEGER PRIMARY KEY CHECK (id = 0),
            events_hash BLOB NOT NULL,
            session BLOB NOT NULL,
            agent TEXT NOT NULL,
            created_at INTEGER NOT NULL,{}
        ) STRICT;",
        lineage::COLUMNS
    )
}

const SCHEMA: &str = "
CREATE TABLE meta (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    fence_epoch INTEGER NOT NULL,
    acp_version INTEGER NOT NULL,
    agent_session TEXT,
    next_seq INTEGER NOT NULL,
    turn INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
CREATE TABLE events (
    key BLOB PRIMARY KEY,
    kind TEXT NOT NULL,
    created_seq INTEGER NOT NULL,
    updated_seq INTEGER NOT NULL UNIQUE,
    body BLOB NOT NULL
) STRICT, WITHOUT ROWID;
";

/// How a session file is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// The session's acp-worker.
    Writer,
    /// Anyone else. Opened read-write with `query_only`, never `mode=ro`,
    /// which cannot share the writer's WAL index.
    Reader,
}

/// One session's log in `sessions/<id>.db`.
#[derive(Debug)]
pub struct SqliteEventStore {
    db: Db,
    origin: SessionOrigin,
    access: Access,
}

fn sqlite_err(path: &Path) -> impl Fn(rusqlite::Error) -> OpenError + '_ {
    move |source| OpenError::Sqlite {
        path: path.to_owned(),
        source,
    }
}

/// Refuses a log another build wrote: another table layout, or events
/// of another shape.
fn check_build(conn: &Connection, path: &Path) -> Result<(), OpenError> {
    let err = sqlite_err(path);
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(&err)?;
    if version != SESSION_DB_VERSION {
        return Err(OpenError::VersionMismatch {
            path: path.to_owned(),
            found: format!("layout {version}"),
            expected: format!("layout {SESSION_DB_VERSION}"),
        });
    }
    let events_hash: Vec<u8> = conn
        .query_row("SELECT events_hash FROM info WHERE id = 0", [], |r| {
            r.get(0)
        })
        .map_err(&err)?;
    if events_hash != core_schema::EVENTS_HASH {
        return Err(OpenError::VersionMismatch {
            path: path.to_owned(),
            found: format!("events {}", hex(&events_hash)),
            expected: format!("events {}", core_schema::events_hash_hex()),
        });
    }
    Ok(())
}

/// Whether the log at `path` is from another build, opening it read-only
/// and changing nothing.
///
/// # Errors
/// It cannot be read, or is not a session log.
pub(crate) fn probe(path: &Path) -> Result<Option<Mismatch>, OpenError> {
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

fn flags() -> OpenFlags {
    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
}

impl SqliteEventStore {
    /// Creates the log of a new session; fails if it already exists.
    ///
    /// # Errors
    /// The file exists or cannot be created.
    pub fn create(root: &StoreRoot, origin: &SessionOrigin) -> Result<Self, OpenError> {
        Self::make(root, origin, None)
    }

    /// Creates the log of a session that starts with a history, as an
    /// import does: the log appears with `events` and `meta` in it, or not
    /// at all.
    ///
    /// # Errors
    /// The file exists or cannot be created, or the events are refused as
    /// [`EventStore::write`] refuses them.
    pub fn import(
        root: &StoreRoot,
        origin: &SessionOrigin,
        events: &[Persisted],
        meta: &SessionMeta,
    ) -> Result<Self, OpenError> {
        Self::make(root, origin, Some((events, meta)))
    }

    fn make(
        root: &StoreRoot,
        origin: &SessionOrigin,
        first: Option<(&[Persisted], &SessionMeta)>,
    ) -> Result<Self, OpenError> {
        static DRAFTS: AtomicU64 = AtomicU64::new(0);
        let path = root.session_path(origin.session);
        let io_err = |source| OpenError::Io {
            path: path.clone(),
            source,
        };
        crate::layout::create_private_dir(root.sessions_dir().as_ref()).map_err(io_err)?;
        if path.exists() {
            return Err(OpenError::Exists(path));
        }
        // Build the log under a private name and publish it complete: a
        // reader listing the directory never sees a half-made file, which
        // would look like a log from another build.
        let draft = path.with_extension(format!(
            "db.draft-{}-{}",
            std::process::id(),
            DRAFTS.fetch_add(1, Ordering::Relaxed)
        ));
        let remove_draft = || {
            for suffix in ["", "-wal", "-shm", "-journal"] {
                let _ = fs::remove_file(format!("{}{suffix}", draft.display()));
            }
        };
        remove_draft();
        let built = Self::initialize(&draft, origin).and_then(|mut conn| {
            if let Some((events, meta)) = first {
                write(&mut conn, events, meta).map_err(|e| OpenError::Refused {
                    path: path.clone(),
                    reason: e.to_string(),
                })?;
            }
            // Closing the only connection checkpoints and deletes the WAL,
            // so the draft is one self-contained file.
            drop(conn);
            Ok(())
        });
        if let Err(e) = built {
            remove_draft();
            return Err(e);
        }
        // A hard link publishes atomically and, unlike rename, never
        // replaces a log another process created meanwhile.
        let published = fs::hard_link(&draft, &path);
        remove_draft();
        match published {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(OpenError::Exists(path));
            }
            Err(e) => return Err(io_err(e)),
        }
        Self::open(root, origin.session, Access::Writer)
    }

    fn initialize(path: &Path, origin: &SessionOrigin) -> Result<Connection, OpenError> {
        let err = sqlite_err(path);
        crate::layout::create_private(path).map_err(|source| OpenError::Io {
            path: path.to_owned(),
            source,
        })?;
        let mut conn = Connection::open_with_flags(path, flags() | OpenFlags::SQLITE_OPEN_CREATE)
            .map_err(&err)?;
        let mode: String = conn
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(&err)?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(OpenError::Corrupt {
                path: path.to_owned(),
                reason: format!("journal_mode is {mode}, WAL required"),
            });
        }
        configure(&conn, false).map_err(&err)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(&err)?;
        tx.execute_batch(&info_schema()).map_err(&err)?;
        tx.execute_batch(SCHEMA).map_err(&err)?;
        let created_at =
            to_sql(origin.created_at.0, "created_at").map_err(|e| OpenError::Corrupt {
                path: path.to_owned(),
                reason: e.to_string(),
            })?;
        let mut values = vec![
            Value::Blob(core_schema::EVENTS_HASH.to_vec()),
            Value::Blob(origin.session.0.to_vec()),
            Value::Text(origin.agent.clone()),
            Value::Integer(created_at),
        ];
        values.extend(lineage::values(&lineage::Lineage {
            workspace: origin.workspace.clone(),
            parent: origin.parent,
            budget: origin.budget,
            run: origin.run,
        }));
        tx.execute(
            &format!(
                "INSERT INTO info (id, events_hash, session, agent, created_at, {}) VALUES (0, {})",
                lineage::NAMES,
                lineage::placeholders(values.len())
            ),
            rusqlite::params_from_iter(values),
        )
        .map_err(&err)?;
        tx.pragma_update(None, "user_version", SESSION_DB_VERSION)
            .map_err(&err)?;
        tx.commit().map_err(&err)?;
        Ok(conn)
    }

    /// Opens an existing log. A file from another build is refused.
    ///
    /// # Errors
    /// The file is missing, from another build, or not a session log.
    pub fn open(root: &StoreRoot, id: SessionId, access: Access) -> Result<Self, OpenError> {
        let path = root.session_path(id);
        if !path.exists() {
            return Err(OpenError::Missing(path));
        }
        let err = sqlite_err(&path);
        let conn = Connection::open_with_flags(&path, flags()).map_err(&err)?;
        configure(&conn, access == Access::Reader).map_err(&err)?;
        let corrupt = |reason: String| OpenError::Corrupt {
            path: path.clone(),
            reason,
        };
        check_build(&conn, &path)?;
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .map_err(&err)?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(corrupt(format!("journal_mode is {mode}, WAL required")));
        }
        let (session, agent, created_at, raw): (Vec<u8>, String, i64, lineage::Raw) = conn
            .query_row(
                &format!(
                    "SELECT session, agent, created_at, {} FROM info WHERE id = 0",
                    lineage::NAMES
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, lineage::raw(r, 3)?)),
            )
            .map_err(&err)?;
        if session != id.0 {
            return Err(corrupt(format!("holds session {}", hex(&session))));
        }
        let lineage::Lineage {
            workspace,
            parent,
            budget,
            run,
        } = lineage::decode(raw).map_err(|e| corrupt(e.to_string()))?;
        let origin = SessionOrigin {
            session: id,
            agent,
            workspace,
            parent,
            budget,
            run,
            created_at: UnixMillis(
                from_sql(created_at, "created_at").map_err(|e| corrupt(e.to_string()))?,
            ),
        };
        Self::start(conn, origin, access, &path)
    }

    fn start(
        conn: Connection,
        origin: SessionOrigin,
        access: Access,
        path: &Path,
    ) -> Result<Self, OpenError> {
        let db = Db::spawn(&hex(&origin.session.0[..4]), conn).map_err(|source| OpenError::Io {
            path: path.to_owned(),
            source,
        })?;
        Ok(Self { db, origin, access })
    }

    #[must_use]
    pub fn access(&self) -> Access {
        self.access
    }
}

fn kind(event: &Event) -> &'static str {
    match event {
        Event::MessageUpsert(_) => "MessageUpsert",
        Event::ToolCallUpsert(_) => "ToolCallUpsert",
        Event::PlanUpsert(_) => "PlanUpsert",
        Event::TerminalUpsert(_) => "TerminalUpsert",
        Event::CompactionUpsert(_) => "CompactionUpsert",
        Event::StateUpdate(_) => "StateUpdate",
        Event::TurnStarted { .. } => "TurnStarted",
        Event::TurnEnded { .. } => "TurnEnded",
        Event::PromptQueued(_) => "PromptQueued",
        Event::PromptDropped(_) => "PromptDropped",
        Event::ApprovalRequested(_) => "ApprovalRequested",
        Event::ApprovalResolved(_) => "ApprovalResolved",
        Event::SubagentUpdate(_) => "SubagentUpdate",
        Event::Notice(_) => "Notice",
        Event::BlobRef(_) => "BlobRef",
    }
}

fn read_meta(conn: &Connection) -> PortResult<Option<SessionMeta>> {
    type Row = (i64, i64, Option<String>, i64, i64, i64);
    let row: Option<Row> = conn
        .query_row(
            "SELECT fence_epoch, acp_version, agent_session, next_seq, turn, updated_at
             FROM meta WHERE id = 0",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(sql)?;
    let Some((fence, acp_version, agent_session, next, turn, updated)) = row else {
        return Ok(None);
    };
    let small = |v: i64, what: &str| {
        u32::try_from(v).map_err(|_| PortError::Corrupt(format!("{what} out of range: {v}")))
    };
    Ok(Some(SessionMeta {
        fence_epoch: FenceEpoch(small(fence, "fence_epoch")?),
        acp_version: u16::try_from(acp_version)
            .map_err(|_| PortError::Corrupt(format!("acp_version out of range: {acp_version}")))?,
        agent_session,
        next_seq: Seq(from_sql(next, "next_seq")?),
        turn: TurnId(small(turn, "turn")?),
        updated_at: UnixMillis(from_sql(updated, "updated_at")?),
    }))
}

fn refused(reason: String) -> PortError {
    PortError::Refused(reason)
}

fn write(conn: &mut Connection, events: &[Persisted], meta: &SessionMeta) -> PortResult<()> {
    // IMMEDIATE takes the write lock up front: a deferred transaction that
    // upgrades later can fail with SQLITE_BUSY without waiting.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    if let Some(previous) = read_meta(&tx)?
        && (meta.fence_epoch < previous.fence_epoch
            || meta.next_seq < previous.next_seq
            || meta.turn < previous.turn
            || meta.updated_at < previous.updated_at)
    {
        return Err(refused(format!(
            "meta goes backwards: {previous:?} -> {meta:?}"
        )));
    }
    {
        let mut existing = tx
            .prepare_cached("SELECT created_seq, updated_seq FROM events WHERE key = ?1")
            .map_err(sql)?;
        let mut taken = tx
            .prepare_cached("SELECT key FROM events WHERE updated_seq = ?1")
            .map_err(sql)?;
        let mut upsert = tx
            .prepare_cached(
                "INSERT INTO events (key, kind, created_seq, updated_seq, body) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (key) DO UPDATE SET kind = excluded.kind, updated_seq = excluded.updated_seq,
                 body = excluded.body",
            )
            .map_err(sql)?;
        for p in events {
            let key = p.event.key();
            let key_bytes = codec::encode(&key);
            let created = to_sql(p.created_seq.0, "created_seq")?;
            let updated = to_sql(p.updated_seq.0, "updated_seq")?;
            if p.created_seq.0 == 0 || p.created_seq > p.updated_seq {
                return Err(refused(format!(
                    "{key:?}: needs 0 < created_seq <= updated_seq, got {} and {}",
                    p.created_seq.0, p.updated_seq.0
                )));
            }
            if p.updated_seq >= meta.next_seq {
                return Err(refused(format!(
                    "{key:?}: updated_seq {} is not below next_seq {}",
                    p.updated_seq.0, meta.next_seq.0
                )));
            }
            let stored: Option<(i64, i64)> = existing
                .query_row([&key_bytes], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .map_err(sql)?;
            if let Some((stored_created, stored_updated)) = stored {
                if updated <= stored_updated {
                    return Err(refused(format!("{key:?}: updated_seq does not advance")));
                }
                if created != stored_created {
                    return Err(refused(format!("{key:?}: created_seq changed")));
                }
            }
            let holder: Option<Vec<u8>> = taken
                .query_row([updated], |r| r.get(0))
                .optional()
                .map_err(sql)?;
            if holder.is_some() {
                return Err(refused(format!(
                    "{key:?}: updated_seq {} is already used",
                    p.updated_seq.0
                )));
            }
            upsert
                .execute(params![
                    key_bytes,
                    kind(&p.event),
                    created,
                    updated,
                    codec::encode(&p.event)
                ])
                .map_err(sql)?;
        }
    }
    tx.execute(
        "INSERT INTO meta (id, fence_epoch, acp_version, agent_session, next_seq, turn, updated_at)
         VALUES (0, ?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (id) DO UPDATE SET fence_epoch = excluded.fence_epoch,
         acp_version = excluded.acp_version, agent_session = excluded.agent_session,
         next_seq = excluded.next_seq, turn = excluded.turn, updated_at = excluded.updated_at",
        params![
            meta.fence_epoch.0,
            meta.acp_version,
            meta.agent_session,
            to_sql(meta.next_seq.0, "next_seq")?,
            meta.turn.0,
            to_sql(meta.updated_at.0, "updated_at")?,
        ],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)
}

/// As [`EventStore::read_since`]: each row's size is read before its
/// body, and the body of a row past the budget is never read.
fn read_since(conn: &Connection, after: Seq, limit: u32, bytes: usize) -> PortResult<LogPage> {
    let mut page = LogPage::default();
    // Sequence numbers above i64::MAX are never stored.
    let Ok(after) = i64::try_from(after.0) else {
        return Ok(page);
    };
    let mut stmt = conn
        .prepare_cached(
            "SELECT created_seq, updated_seq, length(body), body FROM events
             WHERE updated_seq > ?1 ORDER BY updated_seq LIMIT ?2",
        )
        .map_err(sql)?;
    // One more than asked: whether more follow.
    let mut rows = stmt
        .query(params![after, i64::from(limit) + 1])
        .map_err(sql)?;
    let mut taken = 0usize;
    while let Some(row) = rows.next().map_err(sql)? {
        let size = usize::try_from(row.get::<_, i64>(2).map_err(sql)?).unwrap_or(usize::MAX);
        if page.events.len() == limit as usize
            || (!page.events.is_empty() && taken.saturating_add(size) > bytes)
        {
            page.more = true;
            break;
        }
        taken = taken.saturating_add(size);
        let body: Vec<u8> = row.get(3).map_err(sql)?;
        page.events.push(Persisted {
            created_seq: Seq(from_sql(row.get(0).map_err(sql)?, "created_seq")?),
            updated_seq: Seq(from_sql(row.get(1).map_err(sql)?, "updated_seq")?),
            event: codec::decode(&body)
                .map_err(|e| PortError::Corrupt(format!("event body: {e}")))?,
        });
    }
    Ok(page)
}

impl EventStore for SqliteEventStore {
    fn origin(&self) -> &SessionOrigin {
        &self.origin
    }

    fn write(
        &self,
        events: Vec<Persisted>,
        meta: SessionMeta,
    ) -> impl Future<Output = PortResult<()>> + Send {
        let writable = self.access == Access::Writer;
        let call = self.db.call(move |conn| write(conn, &events, &meta));
        async move {
            if !writable {
                return Err(PortError::Refused("opened as a reader".to_owned()));
            }
            call.await
        }
    }

    fn read_since(
        &self,
        after: Seq,
        limit: u32,
        bytes: usize,
    ) -> impl Future<Output = PortResult<LogPage>> + Send {
        self.db
            .call(move |conn| read_since(conn, after, limit, bytes))
    }

    fn meta(&self) -> impl Future<Output = PortResult<Option<SessionMeta>>> + Send {
        self.db.call(|conn| read_meta(conn))
    }

    fn max_updated_seq(&self) -> impl Future<Output = PortResult<Option<Seq>>> + Send {
        self.db.call(|conn| {
            let max: Option<i64> = conn
                .query_row("SELECT max(updated_seq) FROM events", [], |r| r.get(0))
                .map_err(sql)?;
            max.map(|v| from_sql(v, "updated_seq").map(Seq)).transpose()
        })
    }

    fn entity(&self, key: EventKey) -> impl Future<Output = PortResult<Option<Persisted>>> + Send {
        self.db.call(move |conn| {
            let mut stmt = conn
                .prepare_cached("SELECT created_seq, updated_seq, body FROM events WHERE key = ?1")
                .map_err(sql)?;
            let mut rows = stmt.query([codec::encode(&key)]).map_err(sql)?;
            rows.next().map_err(sql)?.map(persisted).transpose()
        })
    }

    fn latest(&self, limit: u32) -> impl Future<Output = PortResult<Vec<Persisted>>> + Send {
        self.db.call(move |conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT created_seq, updated_seq, body FROM events
                     ORDER BY updated_seq DESC LIMIT ?1",
                )
                .map_err(sql)?;
            let mut rows = stmt.query([i64::from(limit)]).map_err(sql)?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(sql)? {
                out.push(persisted(row)?);
            }
            Ok(out)
        })
    }

    fn created_in(
        &self,
        from: Seq,
        to: Seq,
    ) -> impl Future<Output = PortResult<Vec<Persisted>>> + Send {
        self.db.call(move |conn| {
            // Sequence numbers above i64::MAX are never stored.
            let from = i64::try_from(from.0).unwrap_or(i64::MAX);
            let to = i64::try_from(to.0).unwrap_or(i64::MAX);
            let mut stmt = conn
                .prepare_cached(
                    "SELECT created_seq, updated_seq, body FROM events
                     WHERE created_seq BETWEEN ?1 AND ?2 ORDER BY created_seq",
                )
                .map_err(sql)?;
            let mut rows = stmt.query([from, to]).map_err(sql)?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(sql)? {
                out.push(persisted(row)?);
            }
            Ok(out)
        })
    }
}

/// An event read as `created_seq, updated_seq, body`.
fn persisted(row: &rusqlite::Row<'_>) -> PortResult<Persisted> {
    let body: Vec<u8> = row.get(2).map_err(sql)?;
    Ok(Persisted {
        created_seq: Seq(from_sql(row.get(0).map_err(sql)?, "created_seq")?),
        updated_seq: Seq(from_sql(row.get(1).map_err(sql)?, "updated_seq")?),
        event: codec::decode(&body).map_err(|e| PortError::Corrupt(format!("event body: {e}")))?,
    })
}

/// Every event of a log, in `updated_seq` order, read in pages.
///
/// # Errors
/// As [`EventStore::read_since`].
pub async fn read_all<S: EventStore>(store: &S) -> PortResult<Vec<Persisted>> {
    read_after(store, Seq(0)).await
}

/// Every event of a log with `updated_seq > after`, in that order, read in
/// pages.
///
/// # Errors
/// As [`EventStore::read_since`].
pub async fn read_after<S: EventStore>(store: &S, after: Seq) -> PortResult<Vec<Persisted>> {
    const PAGE: u32 = 1024;
    const PAGE_BYTES: usize = 4 << 20;
    let mut out: Vec<Persisted> = Vec::new();
    loop {
        let after = out.last().map_or(after, |p| p.updated_seq);
        let page = store.read_since(after, PAGE, PAGE_BYTES).await?;
        out.extend(page.events);
        if !page.more {
            return Ok(out);
        }
    }
}
