use std::future::Future;
use std::sync::mpsc;

use core_ports::{PortError, PortResult};
use futures::channel::oneshot;
use rusqlite::{Connection, ErrorCode};

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// A connection owned by a dedicated thread. Dropping the handle finishes
/// queued work and closes the connection before it returns, so the file can
/// be moved or deleted right after (Windows refuses that for open files).
#[derive(Debug)]
pub(crate) struct Db {
    jobs: Option<mpsc::Sender<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Db {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            // A panic in a job has already failed that job's caller.
            let _ = thread.join();
        }
    }
}

impl Db {
    pub(crate) fn spawn(name: &str, mut conn: Connection) -> std::io::Result<Self> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name(format!("sqlite {name}"))
            .spawn(move || {
                for job in queue {
                    job(&mut conn);
                }
            })?;
        Ok(Self {
            jobs: Some(jobs),
            thread: Some(thread),
        })
    }

    /// Runs `f` on the connection's thread.
    pub(crate) fn call<T, F>(&self, f: F) -> impl Future<Output = PortResult<T>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> PortResult<T> + Send + 'static,
    {
        let (reply, result) = oneshot::channel();
        let jobs = self.jobs.as_ref().expect("only taken on drop");
        let sent = jobs.send(Box::new(move |conn| {
            // The caller may have stopped waiting; nothing to do then.
            let _ = reply.send(f(conn));
        }));
        async move {
            sent.map_err(|_| PortError::Closed)?;
            result.await.map_err(|_| PortError::Closed)?
        }
    }
}

/// Maps SQLite failures onto what port callers act on.
#[expect(clippy::needless_pass_by_value, reason = "a `map_err` adapter")]
pub(crate) fn sql(e: rusqlite::Error) -> PortError {
    match e.sqlite_error_code() {
        Some(ErrorCode::ConstraintViolation) => PortError::Refused(e.to_string()),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            PortError::Corrupt(e.to_string())
        }
        _ => PortError::Io(e.to_string()),
    }
}

/// Settings every connection gets.
pub(crate) fn configure(conn: &Connection, query_only: bool) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(3))?;
    // Writes are micro-batched, so full durability is affordable.
    conn.pragma_update(None, "synchronous", "FULL")?;
    if query_only {
        conn.pragma_update(None, "query_only", true)?;
    }
    Ok(())
}

pub(crate) fn to_sql(value: u64, what: &str) -> PortResult<i64> {
    i64::try_from(value)
        .map_err(|_| PortError::Refused(format!("{what} {value} exceeds the store's range")))
}

pub(crate) fn from_sql(value: i64, what: &str) -> PortResult<u64> {
    u64::try_from(value).map_err(|_| PortError::Corrupt(format!("{what} is negative: {value}")))
}
