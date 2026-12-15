//! Unix sockets: the endpoint is the socket's path.

use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use core_ports::{PortError, PortResult};
use tokio::net::{UnixListener, UnixStream};

use crate::LocalStream;

/// `sun_path` holds 108 bytes including the terminating NUL.
const MAX_PATH_LEN: usize = 107;

fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Whether `path` can be a socket's: absolute, a file's, short enough.
pub(crate) fn fits(path: &str) -> Result<(), String> {
    if path.len() > MAX_PATH_LEN {
        return Err(format!(
            "socket path {path} is longer than {MAX_PATH_LEN} bytes"
        ));
    }
    let path = Path::new(path);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(format!("socket path {} must be absolute", path.display()));
    }
    Ok(())
}

fn check_path(path: &str) -> PortResult<&Path> {
    fits(path).map_err(PortError::Refused)?;
    Ok(Path::new(path))
}

/// Creates the socket's directory as `0700` if missing, and insists that it
/// is a real directory, owned by this user, with mode exactly `0700`.
fn private_dir(path: &Path) -> PortResult<()> {
    let dir = path
        .parent()
        .expect("an absolute path with a file name has a parent");
    match std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
    {
        Ok(()) => {}
        Err(e) => return Err(PortError::Io(format!("creating {}: {e}", dir.display()))),
    }
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| PortError::Io(format!("{}: {e}", dir.display())))?;
    if !meta.is_dir() || meta.uid() != uid() || meta.permissions().mode() & 0o7777 != 0o700 {
        return Err(PortError::Refused(format!(
            "{} must be a directory owned by uid {} with mode 0700",
            dir.display(),
            uid()
        )));
    }
    Ok(())
}

/// Refuses a peer that runs as another user.
fn same_user(stream: &UnixStream) -> PortResult<()> {
    let cred = stream
        .peer_cred()
        .map_err(|e| PortError::Io(format!("SO_PEERCRED: {e}")))?;
    if cred.uid() == uid() {
        Ok(())
    } else {
        Err(PortError::Refused(format!(
            "peer runs as uid {}, not {}",
            cred.uid(),
            uid()
        )))
    }
}

#[derive(Debug)]
pub(crate) struct Listener {
    inner: UnixListener,
    path: PathBuf,
    /// `<socket>.lock`, exclusively locked for as long as this listener
    /// lives: ownership of the endpoint without probing it. The file itself
    /// is never deleted, because deleting a lock file races with the next
    /// owner opening it.
    _lock: std::fs::File,
}

impl Drop for Listener {
    fn drop(&mut self) {
        // Still under the lock: the socket file is ours.
        let _ = std::fs::remove_file(&self.path);
    }
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().expect("checked").to_owned();
    name.push(".lock");
    path.with_file_name(name)
}

impl Listener {
    pub(crate) fn bind(path: &str) -> PortResult<Self> {
        let path = check_path(path)?;
        private_dir(path)?;
        let lock_path = lock_path(path);
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| PortError::Io(format!("{}: {e}", lock_path.display())))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(PortError::Refused(format!(
                    "{} is already in use",
                    path.display()
                )));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(PortError::Io(format!("{}: {e}", lock_path.display())));
            }
        }
        // Holding the lock, any socket file left here belongs to a listener
        // that died without cleaning up.
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(PortError::Io(format!("{}: {e}", path.display()))),
        }
        let inner = UnixListener::bind(path)
            .map_err(|e| PortError::Io(format!("{}: {e}", path.display())))?;
        Ok(Self {
            inner,
            path: path.to_owned(),
            _lock: lock,
        })
    }

    /// The next connection from this user; others are dropped unanswered.
    pub(crate) async fn accept(&mut self) -> PortResult<LocalStream> {
        loop {
            let (stream, _) = self
                .inner
                .accept()
                .await
                .map_err(|e| PortError::Io(e.to_string()))?;
            if same_user(&stream).is_ok() {
                return Ok(LocalStream::new(stream));
            }
        }
    }
}

pub(crate) async fn connect(path: &str) -> PortResult<LocalStream> {
    let path = check_path(path)?;
    let stream = UnixStream::connect(path)
        .await
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound | ErrorKind::ConnectionRefused => PortError::NotFound,
            _ => PortError::Io(format!("{}: {e}", path.display())),
        })?;
    same_user(&stream)?;
    Ok(LocalStream::new(stream))
}
