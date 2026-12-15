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
//! Frames are `[length u32 BE][payload]`, as on the network. Finishing a
//! side sends the header [`END`] instead of shutting the stream down:
//! named pipes have no half-close, so both platforms mark the end in band.
//! Every method must run inside a tokio runtime.

use core_ports::{
    Duplex, FrameSink, FrameSource, PortError, PortResult, SplitDuplex, WorkerEndpoint, WorkerIpc,
    WorkerListener,
};
use core_schema::codec::{self, MAX_FRAME_LEN};
use core_schema::worker::WorkerHello;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

pub mod presence;
#[cfg(unix)]
mod unix;

/// Where the worker of `session` listens, its presence kept in `workers`
/// (`<root>/run/workers`): a socket there on Unix, a named pipe on Windows.
#[must_use]
pub fn worker_endpoint(
    workers: &std::path::Path,
    session: core_schema::ids::SessionId,
) -> WorkerEndpoint {
    let name = core_schema::hex::hex(&session.0);
    #[cfg(unix)]
    {
        WorkerEndpoint(
            workers
                .join(format!("{name}.sock"))
                .to_string_lossy()
                .into_owned(),
        )
    }
    #[cfg(windows)]
    {
        let _ = workers;
        WorkerEndpoint(format!(r"\\.\pipe\collie-worker-{name}"))
    }
}

/// Whether every worker of a data directory whose presence is kept in
/// `workers` can listen: a Unix socket's path is at most 107 bytes and
/// absolute, which a deep data directory leaves no room for. Asked before
/// any session starts, so none is made that no worker could serve.
///
/// # Errors
/// What is wrong, and what to do.
pub fn workers_can_listen(workers: &std::path::Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let longest = worker_endpoint(workers, core_schema::ids::SessionId([0xff; 16]));
        unix::fits(&longest.0).map_err(|e| {
            format!("{e}: the data directory {} is too deep for its workers' sockets; give a shorter one with --root", workers.parent().and_then(std::path::Path::parent).unwrap_or(workers).display())
        })
    }
    #[cfg(windows)]
    {
        let _ = workers;
        Ok(())
    }
}
pub mod worker;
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

/// The header that finishes a side: a length no frame can have.
const END: [u8; 4] = [0xff; 4];
const _: () = assert!(MAX_FRAME_LEN < u32::MAX as usize);

type Reader = Box<dyn AsyncRead + Send + Unpin>;
type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// One connection, from a peer running as the same user.
#[derive(Debug)]
pub struct LocalStream {
    sink: LocalSink,
    source: LocalSource,
}

/// The sending half of a [`LocalStream`].
pub struct LocalSink {
    write: Writer,
    /// This side sent [`END`].
    finished: bool,
}

/// The receiving half of a [`LocalStream`].
pub struct LocalSource {
    read: Reader,
    /// The peer sent [`END`] or went away.
    ended: bool,
}

impl std::fmt::Debug for LocalSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalSink").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LocalSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalSource").finish_non_exhaustive()
    }
}

impl LocalStream {
    fn new<S: AsyncRead + AsyncWrite + Send + 'static>(stream: S) -> Self {
        let (read, write) = tokio::io::split(stream);
        Self {
            sink: LocalSink {
                write: Box::new(write),
                finished: false,
            },
            source: LocalSource {
                read: Box::new(read),
                ended: false,
            },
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
        self.sink.send(frame).await
    }

    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        self.source.recv().await
    }

    async fn finish(&mut self) -> PortResult<()> {
        self.sink.finish().await
    }
}

impl SplitDuplex for LocalStream {
    type Sink = LocalSink;
    type Source = LocalSource;

    fn split(self) -> (LocalSink, LocalSource) {
        (self.sink, self.source)
    }
}

impl FrameSink for LocalSink {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        if self.finished {
            return Err(PortError::Closed);
        }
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

    async fn finish(&mut self) -> PortResult<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.write.write_all(&END).await.map_err(|e| io(&e))?;
        self.write.flush().await.map_err(|e| io(&e))
    }
}

impl FrameSource for LocalSource {
    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        if self.ended {
            return Ok(None);
        }
        let mut header = [0; 4];
        let mut filled = 0;
        while filled < header.len() {
            match self.read.read(&mut header[filled..]).await {
                Ok(0) if filled == 0 => {
                    self.ended = true;
                    return Ok(None);
                }
                Ok(0) => {
                    return Err(PortError::Corrupt(format!(
                        "stream ended {filled} bytes into a frame header"
                    )));
                }
                Ok(n) => filled += n,
                Err(e) => return Err(io(&e)),
            }
        }
        if header == END {
            self.ended = true;
            return Ok(None);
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

/// Exchanges [`WorkerHello`]s: both sides send theirs first, then read the
/// other's. Each side checks the schema hash itself, so a mismatch is
/// reported on both ends with the other's build.
///
/// # Errors
/// [`PortError::Refused`] when the peer speaks another worker protocol;
/// [`PortError::Corrupt`] when its hello does not decode.
pub async fn hello<D: Duplex>(stream: &mut D, mine: &WorkerHello) -> PortResult<WorkerHello> {
    stream.send(codec::encode(mine)).await?;
    let frame = stream.recv().await?.ok_or(PortError::Closed)?;
    let theirs: WorkerHello =
        codec::decode(&frame).map_err(|e| PortError::Corrupt(format!("worker hello: {e}")))?;
    if theirs.schema_hash != mine.schema_hash {
        let _ = stream.finish().await;
        return Err(PortError::Refused(format!(
            "the other side runs build {}, which speaks another worker protocol; \
             update both to the same build",
            theirs.build_version
        )));
    }
    Ok(theirs)
}

#[cfg(all(test, unix))]
mod endpoint_tests {
    use super::*;

    #[test]
    fn a_data_directory_too_deep_for_sockets_is_said_so_before_any_session() {
        assert_eq!(
            workers_can_listen(std::path::Path::new("/r/run/workers")),
            Ok(())
        );
        let deep = format!("/{}/run/workers", "d".repeat(60));
        let said = workers_can_listen(std::path::Path::new(&deep)).unwrap_err();
        assert!(
            said.contains("too deep") && said.contains("--root"),
            "{said}"
        );
        assert!(workers_can_listen(std::path::Path::new("run/workers")).is_err());
        // The longest a session's endpoint gets, as checked.
        let one = worker_endpoint(
            std::path::Path::new("/r/run/workers"),
            core_schema::ids::SessionId([0; 16]),
        );
        assert_eq!(one.0.len(), "/r/run/workers/".len() + 32 + ".sock".len());
    }
}
