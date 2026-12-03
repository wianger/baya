//! Same-user local IPC between acp-worker and its clients (design §4).
//!
//! - Linux: a Unix socket in a directory that must be mode `0700` and owned
//!   by this user; both sides check the other's UID with `SO_PEERCRED`. A
//!   listener owns its endpoint through an exclusive lock on
//!   `<socket>.lock`, so a socket file left by a crashed listener is
//!   replaced and a live one never is.
//! - Windows: a named pipe whose DACL is `D:P(A;;GA;;;OW)` (owner only),
//!   with `PIPE_REJECT_REMOTE_CLIENTS`; both sides check the other's user
//!   SID.
//!
//! Frames are `[length u32 BE][payload]`, as on the network. Every method
//! must run inside a tokio runtime.

use core_ports::{Duplex, PortError, PortResult, WorkerEndpoint, WorkerIpc, WorkerListener};
use core_schema::codec::{self, MAX_FRAME_LEN};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

/// The local IPC adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalIpc;

/// Accepts connections on one endpoint; frees the endpoint when dropped.
#[derive(Debug)]
pub struct LocalListener(platform::Listener);

type Reader = Box<dyn AsyncRead + Send + Unpin>;
type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// One connection, from a peer running as the same user.
pub struct LocalStream {
    read: Reader,
    write: Writer,
}

impl std::fmt::Debug for LocalStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalStream").finish_non_exhaustive()
    }
}

impl LocalStream {
    fn new<S: AsyncRead + AsyncWrite + Send + 'static>(stream: S) -> Self {
        let (read, write) = tokio::io::split(stream);
        Self {
            read: Box::new(read),
            write: Box::new(write),
        }
    }
}

fn io(error: &std::io::Error) -> PortError {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => {
            PortError::Closed
        }
        _ => PortError::Io(error.to_string()),
    }
}

impl Duplex for LocalStream {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        let header = codec::frame_header(frame.len()).map_err(|_| {
            PortError::Refused(format!(
                "frame of {} bytes exceeds {MAX_FRAME_LEN}",
                frame.len()
            ))
        })?;
        self.write.write_all(&header).await.map_err(|e| io(&e))?;
        self.write.write_all(&frame).await.map_err(|e| io(&e))?;
        self.write.flush().await.map_err(|e| io(&e))
    }

    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        let mut header = [0; 4];
        let mut filled = 0;
        while filled < header.len() {
            match self.read.read(&mut header[filled..]).await {
                Ok(0) if filled == 0 => return Ok(None),
                Ok(0) => {
                    return Err(PortError::Corrupt(format!(
                        "stream ended {filled} bytes into a frame header"
                    )));
                }
                Ok(n) => filled += n,
                Err(e) => return Err(io(&e)),
            }
        }
        let len = codec::frame_len(header).map_err(|e| PortError::Corrupt(e.to_string()))?;
        let mut payload = vec![0; len];
        match self.read.read_exact(&mut payload).await {
            Ok(_) => Ok(Some(payload)),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err(PortError::Corrupt(
                format!("stream ended inside a {len}-byte frame"),
            )),
            Err(e) => Err(io(&e)),
        }
    }

    async fn finish(&mut self) -> PortResult<()> {
        self.write.shutdown().await.map_err(|e| io(&e))
    }
}

impl WorkerIpc for LocalIpc {
    type Stream = LocalStream;
    type Listener = LocalListener;

    fn listen(
        &self,
        endpoint: &WorkerEndpoint,
    ) -> impl Future<Output = PortResult<LocalListener>> + Send {
        std::future::ready(platform::Listener::bind(&endpoint.0).map(LocalListener))
    }

    async fn connect(&self, endpoint: &WorkerEndpoint) -> PortResult<LocalStream> {
        platform::connect(&endpoint.0).await
    }
}

impl WorkerListener for LocalListener {
    type Stream = LocalStream;

    async fn accept(&mut self) -> PortResult<LocalStream> {
        self.0.accept().await
    }
}
