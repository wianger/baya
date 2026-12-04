//! Which workers are alive (design §6), the same way on both platforms and
//! without PIDs or pipe enumeration.
//!
//! A worker holds an exclusive OS lock on `<dir>/<session>.lock` for as
//! long as it runs (`flock` on Linux, `LockFileEx` on Windows, through
//! `std::fs::File::lock`); the OS releases it the instant the process
//! dies, however it dies. How to reach the worker is in
//! `<dir>/<session>.worker`, a separate file: Windows locks are mandatory,
//! so nothing else could read a locked file.
//!
//! A reader that can take the lock knows the worker is dead and cleans up
//! after it. Lock files are never deleted: deleting one races with the next
//! worker opening it.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use core_ports::{PortError, PortResult};
use core_schema::codec;
use core_schema::hex::{hex, unhex};
use core_schema::ids::SessionId;
use core_schema::worker::WorkerRecord;

const LOCK: &str = "lock";
const RECORD: &str = "worker";
const ROOT_LOCK: &str = "cockpitd.lock";
/// A claim waits this long for a scan to let go: 1 s in all.
const CLAIM_TRIES: u32 = 50;
const CLAIM_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

fn io_error(path: &Path, e: &io::Error) -> PortError {
    PortError::Io(format!("{}: {e}", path.display()))
}

fn paths(dir: &Path, session: SessionId) -> (PathBuf, PathBuf) {
    let name = hex(&session.0);
    (
        dir.join(format!("{name}.{LOCK}")),
        dir.join(format!("{name}.{RECORD}")),
    )
}

fn create_dir(dir: &Path) -> PortResult<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir).map_err(|e| io_error(dir, &e))
}

fn open_lock(path: &Path, create: bool) -> io::Result<File> {
    OpenOptions::new()
        .create(create)
        .truncate(false)
        .write(true)
        .open(path)
}

fn remove(path: &Path) -> PortResult<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(path, &e)),
    }
}

/// Exclusive use of a host's data directory: cockpitd holds it for as long
/// as it runs, `cockpit reset-store` while it deletes. The lock file is
/// `<run dir>/cockpitd.lock`, released by the OS however the holder dies.
#[derive(Debug)]
pub struct RootLock {
    _lock: File,
}

impl RootLock {
    /// Takes the data directory whose run directory is `run_dir`.
    ///
    /// # Errors
    /// [`PortError::Refused`] while another process holds it.
    pub fn claim(run_dir: &Path) -> PortResult<Self> {
        create_dir(run_dir)?;
        let path = run_dir.join(ROOT_LOCK);
        let lock = open_lock(&path, true).map_err(|e| io_error(&path, &e))?;
        match lock.try_lock() {
            Ok(()) => Ok(Self { _lock: lock }),
            Err(TryLockError::WouldBlock) => Err(PortError::Refused(format!(
                "{} is held: cockpitd runs, or a reset is under way",
                path.display()
            ))),
            Err(TryLockError::Error(e)) => Err(io_error(&path, &e)),
        }
    }
}

/// A worker's claim on its session: held until dropped or the process
/// dies.
#[derive(Debug)]
pub struct Presence {
    record: PathBuf,
    _lock: File,
}

impl Presence {
    /// Takes `session` for this process. Until [`Presence::publish`], scans
    /// find it [`Found::Starting`].
    ///
    /// # Errors
    /// [`PortError::Refused`] while another worker runs the session.
    pub fn claim(dir: &Path, session: SessionId) -> PortResult<Self> {
        create_dir(dir)?;
        let (lock_path, record_path) = paths(dir, session);
        let lock = open_lock(&lock_path, true).map_err(|e| io_error(&lock_path, &e))?;
        // A scan holds the lock for a moment while it cleans up after a dead
        // worker; a live worker holds it for good.
        let mut tries = 0;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if tries < CLAIM_TRIES => {
                    tries += 1;
                    std::thread::sleep(CLAIM_PAUSE);
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(PortError::Refused(format!(
                        "a worker already runs session {}",
                        hex(&session.0)
                    )));
                }
                Err(TryLockError::Error(e)) => return Err(io_error(&lock_path, &e)),
            }
        }
        // A dead predecessor's record, if no scan cleaned it up yet.
        remove(&record_path)?;
        Ok(Self {
            record: record_path,
            _lock: lock,
        })
    }

    /// Says how to reach this worker: call it once the worker listens, so
    /// whoever finds the record can connect.
    ///
    /// # Errors
    /// The record cannot be written.
    pub fn publish(&self, record: &WorkerRecord) -> PortResult<()> {
        // Written aside and renamed, so a reader never sees half of it.
        let partial = self.record.with_extension(format!("{RECORD}.partial"));
        fs::write(&partial, codec::encode(record)).map_err(|e| io_error(&partial, &e))?;
        fs::rename(&partial, &self.record).map_err(|e| io_error(&self.record, &e))
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        // Still under the lock: the record is ours.
        let _ = fs::remove_file(&self.record);
    }
}

/// A session's worker, as a scan found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Live {
        session: SessionId,
        record: WorkerRecord,
    },
    /// Locked, but its record is missing or unreadable: it is starting, or
    /// belongs to another build. Scan again later.
    Starting { session: SessionId },
    /// It died; what it left behind is cleaned up. Its session can be
    /// resumed.
    Dead { session: SessionId },
}

/// Every session with a lock in `dir`, alive or not.
///
/// # Errors
/// I/O failures other than a missing directory.
pub fn scan(dir: &Path) -> PortResult<Vec<Found>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_error(dir, &e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| io_error(dir, &e))?;
        let name = entry.file_name();
        let Some(session) = name
            .to_str()
            .and_then(|n| n.strip_suffix(&format!(".{LOCK}")))
            .and_then(unhex::<16>)
            .map(SessionId)
        else {
            continue;
        };
        found.push(probe(dir, session)?);
    }
    found.sort_by_key(|f| match f {
        Found::Live { session, .. } | Found::Starting { session } | Found::Dead { session } => {
            *session
        }
    });
    Ok(found)
}

/// One session's worker.
///
/// # Errors
/// I/O failures.
pub fn probe(dir: &Path, session: SessionId) -> PortResult<Found> {
    let (lock_path, record_path) = paths(dir, session);
    let lock = match open_lock(&lock_path, false) {
        Ok(lock) => lock,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Found::Dead { session }),
        Err(e) => return Err(io_error(&lock_path, &e)),
    };
    match lock.try_lock() {
        Ok(()) => {
            // Nobody holds it: the worker is gone. Clean up under the lock,
            // so a worker starting now waits for us.
            remove(&record_path)?;
            remove(&record_path.with_extension(format!("{RECORD}.partial")))?;
            drop(lock);
            Ok(Found::Dead { session })
        }
        Err(TryLockError::WouldBlock) => match fs::read(&record_path) {
            Ok(bytes) => Ok(match codec::decode::<WorkerRecord>(&bytes) {
                Ok(record) => Found::Live { session, record },
                Err(_) => Found::Starting { session },
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Found::Starting { session }),
            Err(e) => Err(io_error(&record_path, &e)),
        },
        Err(TryLockError::Error(e)) => Err(io_error(&lock_path, &e)),
    }
}
