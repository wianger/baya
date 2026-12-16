use std::future::Future;
use std::path::Path;

use core_ports::{IndexStore, PortError, PortResult, Reached, SearchHit, SessionEntry};
use core_schema::collab::SessionRef;
use core_schema::ids::{DeviceId, MessageId, PromptId, Seq, SessionId, TurnId, UnixMillis};
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior, params};

use crate::db::{Db, configure, from_sql, sql, to_sql};
use crate::layout::{OpenError, StoreRoot};
use crate::lineage;

/// Layout version of `index.db`. The index is derived data: a file with
/// another version is deleted and rebuilt by [`reconcile`](crate::reconcile).
pub const INDEX_DB_VERSION: i32 = 10;

fn sessions_schema() -> String {
    format!(
        "CREATE TABLE sessions (
            id BLOB PRIMARY KEY,
            title TEXT,
            user_title TEXT,
            agent TEXT NOT NULL,
            agent_session TEXT,
            max_updated_seq INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,{}
        ) STRICT, WITHOUT ROWID;",
        lineage::COLUMNS
    )
}

const SCHEMA: &str = "
CREATE INDEX sessions_by_update ON sessions (updated_at DESC, id);
-- Which Collie session an agent's own session is bound to.
CREATE INDEX sessions_by_agent_session ON sessions (agent, agent_session)
    WHERE agent_session IS NOT NULL;
-- What live workers hold (design §6): written before a claim is granted,
-- replaced by each Holding report, deleted on release or death.
CREATE TABLE coord_claims (
    resource TEXT PRIMARY KEY,
    session BLOB NOT NULL CHECK (length(session) = 16)
) STRICT, WITHOUT ROWID;
-- What each caller's last prompt reached in each target, here or on
-- another host: a turn, or a prompt still queued. What a wait with no turn
-- named waits for. Gone with either session.
CREATE TABLE deliveries (
    caller_host TEXT NOT NULL CHECK (length(caller_host) BETWEEN 1 AND 64),
    caller BLOB NOT NULL CHECK (length(caller) = 16),
    target BLOB NOT NULL CHECK (length(target) = 16),
    turn INTEGER,
    prompt BLOB CHECK (length(prompt) = 16),
    CHECK ((turn IS NULL) != (prompt IS NULL)),
    PRIMARY KEY (caller_host, caller, target)
) STRICT, WITHOUT ROWID;
CREATE INDEX deliveries_by_target ON deliveries (target);
CREATE TABLE message_text (
    id INTEGER PRIMARY KEY,
    session BLOB NOT NULL,
    message TEXT NOT NULL,
    text TEXT NOT NULL,
    UNIQUE (session, message)
) STRICT;
-- Trigram tokens make every substring of three or more characters
-- searchable, CJK included, without word segmentation.
CREATE VIRTUAL TABLE message_fts USING fts5 (
    text, content = 'message_text', content_rowid = 'id', tokenize = 'trigram'
);
CREATE TRIGGER message_text_insert AFTER INSERT ON message_text BEGIN
    INSERT INTO message_fts (rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER message_text_delete AFTER DELETE ON message_text BEGIN
    INSERT INTO message_fts (message_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER message_text_update AFTER UPDATE ON message_text BEGIN
    INSERT INTO message_fts (message_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO message_fts (rowid, text) VALUES (new.id, new.text);
END;
";

/// collied's index in `index.db`. Only collied opens it.
#[derive(Debug)]
pub struct SqliteIndexStore {
    db: Db,
    recreated: bool,
}

impl SqliteIndexStore {
    /// Opens the index, creating it, or recreating it empty when it is from
    /// another build. Run [`reconcile`](crate::reconcile) afterwards.
    ///
    /// # Errors
    /// The file cannot be created or opened.
    pub fn open(root: &StoreRoot) -> Result<Self, OpenError> {
        let path = root.index_path();
        let err = |source| OpenError::Sqlite {
            path: path.clone(),
            source,
        };
        crate::layout::make_private(root.path()).map_err(|source| OpenError::Io {
            path: root.path().to_owned(),
            source,
        })?;
        crate::layout::create_private(&path).map_err(|source| OpenError::Io {
            path: path.clone(),
            source,
        })?;
        let mut conn = Self::connect(&path).map_err(err)?;
        let version: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(err)?;
        let recreated = version != INDEX_DB_VERSION;
        if recreated {
            if version != 0 {
                drop(conn);
                crate::layout::remove_db(&path)?;
                crate::layout::create_private(&path).map_err(|source| OpenError::Io {
                    path: path.clone(),
                    source,
                })?;
                conn = Self::connect(&path).map_err(err)?;
            }
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(err)?;
            tx.execute_batch(&sessions_schema()).map_err(err)?;
            tx.execute_batch(SCHEMA).map_err(err)?;
            tx.pragma_update(None, "user_version", INDEX_DB_VERSION)
                .map_err(err)?;
            tx.commit().map_err(err)?;
        }
        let db = Db::spawn("index", conn).map_err(|source| OpenError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(Self { db, recreated })
    }

    /// Whether this open created the index empty: it was missing or from
    /// another build, and everything only it recorded is gone.
    #[must_use]
    pub fn was_recreated(&self) -> bool {
        self.recreated
    }

    fn connect(path: &Path) -> rusqlite::Result<Connection> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        configure(&conn, false)?;
        Ok(conn)
    }
}

/// Searches the index as a reader, without collied (the desktop does).
/// Opened afresh for each search, read-write with `query_only` so it shares
/// collied's WAL: collied may delete and rebuild the file at any time,
/// and a handle kept open would go on reading the deleted one.
///
/// # Errors
/// [`PortError::NotFound`] while there is no index of this build (none yet,
/// or one collied has still to rebuild); otherwise it cannot be read.
pub fn search_index(root: &StoreRoot, query: &str, limit: u32) -> PortResult<Vec<SearchHit>> {
    let path = root.index_path();
    if !path.exists() {
        return Err(PortError::NotFound);
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sql)?;
    configure(&conn, true).map_err(sql)?;
    let version: i32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(sql)?;
    if version != INDEX_DB_VERSION {
        return Err(PortError::NotFound);
    }
    search(&conn, query, limit)
}

/// A query for session entries, as [`raw_entry`] reads them.
fn select_entries(rest: &str) -> String {
    format!(
        "SELECT id, title, user_title, agent, agent_session, max_updated_seq, updated_at, {} \
         FROM sessions {rest}",
        lineage::NAMES
    )
}

type RawEntry = (
    Vec<u8>,
    (Option<String>, Option<String>),
    String,
    Option<String>,
    i64,
    i64,
    lineage::Raw,
);

fn raw_entry(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawEntry> {
    Ok((
        r.get(0)?,
        (r.get(1)?, r.get(2)?),
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        lineage::raw(r, 7)?,
    ))
}

fn entry(
    (id, (agent_title, user_title), agent, agent_session, max, updated, raw): RawEntry,
) -> PortResult<SessionEntry> {
    let lineage::Lineage {
        workspace,
        parent,
        budget,
        run,
    } = lineage::decode(raw)?;
    Ok(SessionEntry {
        id: session_id(id)?,
        titles: core_schema::event::Titles {
            agent: agent_title,
            user: user_title,
        },
        agent,
        workspace,
        parent,
        budget,
        run,
        agent_session,
        max_updated_seq: Seq(from_sql(max, "max_updated_seq")?),
        updated_at: UnixMillis(from_sql(updated, "updated_at")?),
    })
}

fn session_id(bytes: Vec<u8>) -> PortResult<SessionId> {
    Ok(SessionId(bytes.try_into().map_err(|_| {
        PortError::Corrupt("session id is not 16 bytes".to_owned())
    })?))
}

fn session_exists(conn: &Connection, id: SessionId) -> PortResult<bool> {
    conn.query_row("SELECT 1 FROM sessions WHERE id = ?1", [&id.0[..]], |_| {
        Ok(())
    })
    .optional()
    .map(|found| found.is_some())
    .map_err(sql)
}

/// `LIKE` pattern matching `query` literally anywhere, with `\` escaping.
fn like_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for c in query.chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// An FTS5 string literal: matched as one phrase, i.e. a substring.
fn fts_phrase(query: &str) -> String {
    format!("\"{}\"", query.replace('"', "\"\""))
}

/// Up to `CONTEXT` characters around the first match.
fn snippet(text: &str, query: &str) -> String {
    const CONTEXT: usize = 32;
    let Some(at) = text.to_ascii_lowercase().find(&query.to_ascii_lowercase()) else {
        return String::new();
    };
    let end = at + query.len();
    let start = text[..at]
        .char_indices()
        .rev()
        .nth(CONTEXT - 1)
        .map_or(0, |(i, _)| i);
    let stop = text[end..]
        .char_indices()
        .nth(CONTEXT)
        .map_or(text.len(), |(i, _)| end + i);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&text[start..stop]);
    if stop < text.len() {
        out.push('…');
    }
    out
}

fn search(conn: &Connection, query: &str, limit: u32) -> PortResult<Vec<SearchHit>> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let like = like_pattern(query);
    // FTS5 narrows the candidates when the query has a trigram; LIKE then
    // applies the exact contract (literal, ASCII case folding) on both paths.
    let (sql_text, fts) = if query.chars().count() >= 3 {
        (
            "SELECT t.session, t.message, t.text FROM message_fts f JOIN message_text t ON t.id = f.rowid
             WHERE message_fts MATCH ?3 AND t.text LIKE ?1 ESCAPE '\\' ORDER BY f.rank LIMIT ?2",
            Some(fts_phrase(query)),
        )
    } else {
        (
            "SELECT session, message, text FROM message_text WHERE text LIKE ?1 ESCAPE '\\'
             ORDER BY id DESC LIMIT ?2",
            None,
        )
    };
    let mut stmt = conn.prepare_cached(sql_text).map_err(sql)?;
    let map = |r: &rusqlite::Row<'_>| {
        Ok((
            r.get::<_, Vec<u8>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    };
    let rows = match &fts {
        Some(phrase) => stmt.query_map(params![like, i64::from(limit), phrase], map),
        None => stmt.query_map(params![like, i64::from(limit)], map),
    }
    .map_err(sql)?;
    rows.map(|row| {
        let (session, message, text) = row.map_err(sql)?;
        Ok(SearchHit {
            session: SessionId(
                session
                    .try_into()
                    .map_err(|_| PortError::Corrupt("session id is not 16 bytes".to_owned()))?,
            ),
            message: MessageId(message),
            snippet: snippet(&text, query),
        })
    })
    .collect()
}

impl IndexStore for SqliteIndexStore {
    fn upsert_session(&self, entry: SessionEntry) -> impl Future<Output = PortResult<()>> + Send {
        self.db.call(move |conn| {
            let mut values = vec![
                Value::Blob(entry.id.0.to_vec()),
                entry.titles.agent.map_or(Value::Null, Value::Text),
                entry.titles.user.map_or(Value::Null, Value::Text),
                Value::Text(entry.agent),
                entry.agent_session.map_or(Value::Null, Value::Text),
                Value::Integer(to_sql(entry.max_updated_seq.0, "max_updated_seq")?),
                Value::Integer(to_sql(entry.updated_at.0, "updated_at")?),
            ];
            values.extend(lineage::values(&lineage::Lineage {
                workspace: entry.workspace,
                parent: entry.parent,
                budget: entry.budget,
                run: entry.run,
            }));
            let updates = [
                "title",
                "user_title",
                "agent",
                "agent_session",
                "max_updated_seq",
                "updated_at",
            ]
            .into_iter()
            .chain(lineage::NAMES.split(',').map(str::trim))
            .map(|c| format!("{c} = excluded.{c}"))
            .collect::<Vec<_>>()
            .join(", ");
            conn.execute(
                &format!(
                    "INSERT INTO sessions
                     (id, title, user_title, agent, agent_session, max_updated_seq, updated_at, {})
                     VALUES ({}) ON CONFLICT (id) DO UPDATE SET {updates}",
                    lineage::NAMES,
                    lineage::placeholders(values.len())
                ),
                rusqlite::params_from_iter(values),
            )
            .map_err(sql)?;
            Ok(())
        })
    }

    fn remove_session(&self, id: SessionId) -> impl Future<Output = PortResult<()>> + Send {
        self.db.call(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql)?;
            if tx
                .execute("DELETE FROM sessions WHERE id = ?1", [&id.0[..]])
                .map_err(sql)?
                == 0
            {
                return Err(PortError::NotFound);
            }
            tx.execute("DELETE FROM message_text WHERE session = ?1", [&id.0[..]])
                .map_err(sql)?;
            tx.execute(
                "DELETE FROM deliveries WHERE caller = ?1 OR target = ?1",
                [&id.0[..]],
            )
            .map_err(sql)?;
            tx.commit().map_err(sql)
        })
    }

    fn sessions(&self) -> impl Future<Output = PortResult<Vec<SessionEntry>>> + Send {
        self.db.call(|conn| {
            let mut stmt = conn
                .prepare_cached(&select_entries("ORDER BY updated_at DESC, id"))
                .map_err(sql)?;
            let rows = stmt.query_map([], raw_entry).map_err(sql)?;
            rows.map(|row| entry(row.map_err(sql)?)).collect()
        })
    }

    fn session(
        &self,
        id: SessionId,
    ) -> impl Future<Output = PortResult<Option<SessionEntry>>> + Send {
        self.db.call(move |conn| {
            conn.prepare_cached(&select_entries("WHERE id = ?1"))
                .map_err(sql)?
                .query_row([&id.0[..]], raw_entry)
                .optional()
                .map_err(sql)?
                .map(entry)
                .transpose()
        })
    }

    fn index_text(
        &self,
        session: SessionId,
        messages: Vec<(MessageId, String)>,
    ) -> impl Future<Output = PortResult<()>> + Send {
        self.db.call(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql)?;
            if !session_exists(&tx, session)? {
                return Err(PortError::NotFound);
            }
            {
                let mut upsert = tx
                    .prepare_cached(
                        "INSERT INTO message_text (session, message, text) VALUES (?1, ?2, ?3)
                         ON CONFLICT (session, message) DO UPDATE SET text = excluded.text
                         WHERE text != excluded.text",
                    )
                    .map_err(sql)?;
                for (message, text) in messages {
                    upsert
                        .execute(params![&session.0[..], message.0, text])
                        .map_err(sql)?;
                }
            }
            tx.commit().map_err(sql)
        })
    }

    fn search(
        &self,
        query: &str,
        limit: u32,
    ) -> impl Future<Output = PortResult<Vec<SearchHit>>> + Send {
        let query = query.to_owned();
        self.db.call(move |conn| search(conn, &query, limit))
    }

    fn claims(&self) -> impl Future<Output = PortResult<Vec<(String, SessionId)>>> + Send {
        self.db.call(|conn| {
            let mut stmt = conn
                .prepare_cached("SELECT resource, session FROM coord_claims ORDER BY resource")
                .map_err(sql)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                })
                .map_err(sql)?;
            rows.map(|row| {
                let (resource, session) = row.map_err(sql)?;
                Ok((resource, session_id(session)?))
            })
            .collect()
        })
    }

    fn deliveries(
        &self,
    ) -> impl Future<Output = PortResult<Vec<(SessionRef, SessionId, Reached)>>> + Send {
        self.db.call(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT caller_host, caller, target, turn, prompt FROM deliveries
                     ORDER BY caller_host, caller, target",
                )
                .map_err(sql)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        (r.get::<_, Option<i64>>(3)?, r.get::<_, Option<Vec<u8>>>(4)?),
                    ))
                })
                .map_err(sql)?;
            let corrupt = |what: &str| PortError::Corrupt(format!("deliveries: {what}"));
            let id = |bytes: Vec<u8>| {
                <[u8; 16]>::try_from(bytes)
                    .map(SessionId)
                    .map_err(|_| corrupt("a session id"))
            };
            rows.map(|row| {
                let (host, caller, target, reached) = row.map_err(sql)?;
                let caller = SessionRef {
                    host: DeviceId::new(&host).map_err(|_| corrupt("a host id"))?,
                    session: id(caller)?,
                };
                let reached = match reached {
                    (Some(turn), None) => {
                        Reached::Turn(TurnId(u32::try_from(turn).map_err(|_| corrupt("a turn"))?))
                    }
                    (None, Some(prompt)) => Reached::Prompt(PromptId(
                        prompt.try_into().map_err(|_| corrupt("a prompt id"))?,
                    )),
                    _ => return Err(corrupt("what was reached")),
                };
                Ok((caller, id(target)?, reached))
            })
            .collect()
        })
    }

    fn record_delivery(
        &self,
        caller: SessionRef,
        target: SessionId,
        reached: Reached,
    ) -> impl Future<Output = PortResult<()>> + Send {
        let (turn, prompt) = match reached {
            Reached::Turn(turn) => (Some(i64::from(turn.0)), None),
            Reached::Prompt(prompt) => (None, Some(prompt.0.to_vec())),
        };
        self.db.call(move |conn| {
            conn.execute(
                "INSERT INTO deliveries (caller_host, caller, target, turn, prompt)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (caller_host, caller, target)
                 DO UPDATE SET turn = excluded.turn, prompt = excluded.prompt",
                params![
                    caller.host.as_str(),
                    &caller.session.0[..],
                    &target.0[..],
                    turn,
                    prompt
                ],
            )
            .map_err(sql)?;
            Ok(())
        })
    }

    fn apply_claims(
        &self,
        changes: Vec<(String, Option<SessionId>)>,
    ) -> impl Future<Output = PortResult<()>> + Send {
        self.db.call(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql)?;
            for (resource, holder) in changes {
                match holder {
                    Some(session) => tx.execute(
                        "INSERT INTO coord_claims (resource, session) VALUES (?1, ?2)
                         ON CONFLICT (resource) DO UPDATE SET session = excluded.session",
                        params![resource, &session.0[..]],
                    ),
                    None => tx.execute("DELETE FROM coord_claims WHERE resource = ?1", [resource]),
                }
                .map_err(sql)?;
            }
            tx.commit().map_err(sql)
        })
    }

    fn replace_claims(
        &self,
        session: SessionId,
        resources: Vec<String>,
    ) -> impl Future<Output = PortResult<()>> + Send {
        self.db.call(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql)?;
            tx.execute(
                "DELETE FROM coord_claims WHERE session = ?1",
                [&session.0[..]],
            )
            .map_err(sql)?;
            {
                let mut insert = tx
                    .prepare_cached(
                        "INSERT INTO coord_claims (resource, session) VALUES (?1, ?2)
                         ON CONFLICT (resource) DO UPDATE SET session = excluded.session",
                    )
                    .map_err(sql)?;
                for resource in resources {
                    insert
                        .execute(params![resource, &session.0[..]])
                        .map_err(sql)?;
                }
            }
            tx.commit().map_err(sql)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_keep_char_boundaries_and_mark_cuts() {
        let text = format!("{}needle{}", "前".repeat(40), "后".repeat(40));
        let s = snippet(&text, "NEEDLE");
        assert_eq!(s, format!("…{}needle{}…", "前".repeat(32), "后".repeat(32)));
        assert_eq!(snippet("short needle", "needle"), "short needle");
    }

    #[test]
    fn query_escaping() {
        assert_eq!(like_pattern(r"5%_\x"), r"%5\%\_\\x%");
        assert_eq!(fts_phrase(r#"say "hi""#), r#""say ""hi""""#);
    }
}
