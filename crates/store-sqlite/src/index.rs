use std::fs;
use std::future::Future;
use std::path::Path;

use core_ports::{IndexStore, PortError, PortResult, SearchHit, SessionEntry};
use core_schema::ids::{MessageId, Seq, SessionId, UnixMillis};
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior, params};

use crate::db::{Db, configure, from_sql, sql, to_sql};
use crate::layout::{OpenError, StoreRoot};

/// Layout version of `index.db`. The index is derived data: a file with
/// another version is deleted and rebuilt by [`reconcile`](crate::reconcile).
pub const INDEX_DB_VERSION: i32 = 1;

const SCHEMA: &str = "
CREATE TABLE sessions (
    id BLOB PRIMARY KEY,
    title TEXT NOT NULL,
    agent TEXT NOT NULL,
    worktree TEXT NOT NULL,
    max_updated_seq INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX sessions_by_update ON sessions (updated_at DESC, id);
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

/// cockpitd's index in `index.db`. Only cockpitd opens it.
#[derive(Debug)]
pub struct SqliteIndexStore {
    db: Db,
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
        fs::create_dir_all(root.path()).map_err(|source| OpenError::Io {
            path: root.path().to_owned(),
            source,
        })?;
        let mut conn = Self::connect(&path).map_err(err)?;
        let version: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(err)?;
        if version != INDEX_DB_VERSION {
            if version != 0 {
                drop(conn);
                for suffix in ["", "-wal", "-shm"] {
                    match fs::remove_file(format!("{}{suffix}", path.display())) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(source) => return Err(OpenError::Io { path, source }),
                    }
                }
                conn = Self::connect(&path).map_err(err)?;
            }
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(err)?;
            tx.execute_batch(SCHEMA).map_err(err)?;
            tx.pragma_update(None, "user_version", INDEX_DB_VERSION)
                .map_err(err)?;
            tx.commit().map_err(err)?;
        }
        let db = Db::spawn("index", conn).map_err(|source| OpenError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(Self { db })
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
            conn.execute(
                "INSERT INTO sessions (id, title, agent, worktree, max_updated_seq, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (id) DO UPDATE SET title = excluded.title, agent = excluded.agent,
                 worktree = excluded.worktree, max_updated_seq = excluded.max_updated_seq,
                 updated_at = excluded.updated_at",
                params![
                    &entry.id.0[..],
                    entry.title,
                    entry.agent,
                    entry.worktree,
                    to_sql(entry.max_updated_seq.0, "max_updated_seq")?,
                    to_sql(entry.updated_at.0, "updated_at")?,
                ],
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
            tx.commit().map_err(sql)
        })
    }

    fn sessions(&self) -> impl Future<Output = PortResult<Vec<SessionEntry>>> + Send {
        self.db.call(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, title, agent, worktree, max_updated_seq, updated_at FROM sessions
                     ORDER BY updated_at DESC, id",
                )
                .map_err(sql)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                })
                .map_err(sql)?;
            rows.map(|row| {
                let (id, title, agent, worktree, max, updated) = row.map_err(sql)?;
                Ok(SessionEntry {
                    id: SessionId(id.try_into().map_err(|_| {
                        PortError::Corrupt("session id is not 16 bytes".to_owned())
                    })?),
                    title,
                    agent,
                    worktree,
                    max_updated_seq: Seq(from_sql(max, "max_updated_seq")?),
                    updated_at: UnixMillis(from_sql(updated, "updated_at")?),
                })
            })
            .collect()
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
