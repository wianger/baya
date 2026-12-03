//! [`Duplex`] over one QUIC bidirectional stream: `[length u32 BE][payload]`
//! frames, each at most [`MAX_FRAME_LEN`] bytes.

use core_ports::{CloseReason, Duplex, FrameSink, FrameSource, PortError, PortResult, SplitDuplex};
use core_schema::codec::{self, MAX_FRAME_LEN};
use iroh::endpoint::{
    ConnectionError, ReadError, ReadExactError, RecvStream, SendStream, VarInt, WriteError,
};

/// How a connection ended, as far as this side can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// This side closed it.
    Locally,
    /// The peer closed it with a reason this build knows.
    ByPeer(CloseReason),
    /// The peer closed it with an unknown code, or the path died.
    Lost,
}

impl Ended {
    pub(crate) fn from_error(error: &ConnectionError) -> Self {
        match error {
            ConnectionError::LocallyClosed => Self::Locally,
            ConnectionError::ApplicationClosed(close) => {
                CloseReason::from_code(close.error_code.into_inner())
                    .map_or(Self::Lost, Self::ByPeer)
            }
            _ => Self::Lost,
        }
    }
}

pub(crate) fn code(reason: CloseReason) -> VarInt {
    VarInt::from_u32(reason.code())
}

pub(crate) fn connection_error(error: &ConnectionError) -> PortError {
    match error {
        ConnectionError::TimedOut => PortError::Timeout,
        _ => PortError::Closed,
    }
}

fn read_error(error: &ReadError) -> PortError {
    match error {
        ReadError::ConnectionLost(e) => connection_error(e),
        ReadError::Reset(_) | ReadError::ClosedStream => PortError::Closed,
        ReadError::ZeroRttRejected => PortError::Io(error.to_string()),
    }
}

fn write_error(error: &WriteError) -> PortError {
    match error {
        WriteError::ConnectionLost(e) => connection_error(e),
        WriteError::Stopped(_) | WriteError::ClosedStream => PortError::Closed,
        WriteError::ZeroRttRejected => PortError::Io(error.to_string()),
    }
}

/// One framed stream of an [`IrohTransport`](crate::IrohTransport).
#[derive(Debug)]
pub struct IrohStream {
    send: SendStream,
    recv: RecvStream,
}

impl IrohStream {
    pub(crate) fn new(send: SendStream, recv: RecvStream) -> Self {
        Self { send, recv }
    }

    /// Reads one frame; `None` when the peer finished exactly at a frame
    /// boundary.
    pub(crate) async fn read_frame(recv: &mut RecvStream) -> PortResult<Option<Vec<u8>>> {
        let mut header = [0; 4];
        match recv.read_exact(&mut header).await {
            Ok(()) => {}
            Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
            Err(ReadExactError::FinishedEarly(n)) => {
                return Err(PortError::Corrupt(format!(
                    "stream ended {n} bytes into a frame header"
                )));
            }
            Err(ReadExactError::ReadError(e)) => return Err(read_error(&e)),
        }
        let len = codec::frame_len(header).map_err(|e| PortError::Corrupt(e.to_string()))?;
        let mut payload = vec![0; len];
        match recv.read_exact(&mut payload).await {
            Ok(()) => Ok(Some(payload)),
            Err(ReadExactError::FinishedEarly(n)) => Err(PortError::Corrupt(format!(
                "stream ended {n} bytes into a {len}-byte frame"
            ))),
            Err(ReadExactError::ReadError(e)) => Err(read_error(&e)),
        }
    }

    pub(crate) async fn write_frame(send: &mut SendStream, frame: &[u8]) -> PortResult<()> {
        let header = codec::frame_header(frame.len()).map_err(|_| {
            PortError::Refused(format!(
                "frame of {} bytes exceeds {MAX_FRAME_LEN}",
                frame.len()
            ))
        })?;
        send.write_all(&header).await.map_err(|e| write_error(&e))?;
        send.write_all(frame).await.map_err(|e| write_error(&e))
    }
}

impl Duplex for IrohStream {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        Self::write_frame(&mut self.send, &frame).await
    }

    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        Self::read_frame(&mut self.recv).await
    }

    fn finish(&mut self) -> impl Future<Output = PortResult<()>> + Send {
        std::future::ready(self.send.finish().map_err(|_| PortError::Closed))
    }
}

/// The sending half of a split [`IrohStream`].
#[derive(Debug)]
pub struct IrohSink(SendStream);

/// The receiving half of a split [`IrohStream`].
#[derive(Debug)]
pub struct IrohSource(RecvStream);

impl FrameSink for IrohSink {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        IrohStream::write_frame(&mut self.0, &frame).await
    }

    fn finish(&mut self) -> impl Future<Output = PortResult<()>> + Send {
        std::future::ready(self.0.finish().map_err(|_| PortError::Closed))
    }
}

impl FrameSource for IrohSource {
    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        IrohStream::read_frame(&mut self.0).await
    }
}

impl SplitDuplex for IrohStream {
    type Sink = IrohSink;
    type Source = IrohSource;

    fn split(self) -> (IrohSink, IrohSource) {
        (IrohSink(self.send), IrohSource(self.recv))
    }
}
