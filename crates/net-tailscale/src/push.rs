//! The one framed connection between a host and the push relay (design
//! §6): past a Hello with `PUSH_SCHEMA_HASH` and the relay's `WhoIs`,
//! frames both ways, no group and no heartbeat. It ends when its peer
//! loses its place in the Tailnet.

use std::sync::Arc;

use core_ports::{Duplex, FrameSink, FrameSource, PortError, PortResult, SplitDuplex};
use core_schema::codec::MAX_FRAME_LEN;
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::watch;

use crate::wire::{self, Wire};

/// A push connection. `recv` is not cancel-safe, as with every
/// [`Duplex`].
#[derive(Debug)]
pub struct PushStream {
    sink: PushSink,
    source: PushSource,
}

#[derive(Debug)]
pub struct PushSink {
    write: OwnedWriteHalf,
    /// Finished: nothing more goes out.
    finished: bool,
    killed: watch::Receiver<bool>,
    /// The switch lives as long as the stream; the node holds it weakly.
    _kill: Arc<watch::Sender<bool>>,
}

#[derive(Debug)]
pub struct PushSource {
    read: OwnedReadHalf,
    killed: watch::Receiver<bool>,
    _kill: Arc<watch::Sender<bool>>,
}

impl PushStream {
    /// The stream, and the switch that ends it.
    pub(crate) fn new(stream: TcpStream) -> (Self, Arc<watch::Sender<bool>>) {
        let (kill, killed) = watch::channel(false);
        let kill = Arc::new(kill);
        let (read, write) = stream.into_split();
        (
            Self {
                sink: PushSink {
                    write,
                    finished: false,
                    killed: killed.clone(),
                    _kill: Arc::clone(&kill),
                },
                source: PushSource {
                    read,
                    killed,
                    _kill: Arc::clone(&kill),
                },
            },
            kill,
        )
    }
}

fn io(e: &std::io::Error) -> PortError {
    PortError::Io(e.to_string())
}

impl FrameSink for PushSink {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        if self.finished || *self.killed.borrow() {
            return Err(PortError::Closed);
        }
        if frame.len() > MAX_FRAME_LEN {
            return Err(PortError::Refused(format!(
                "a frame of {} bytes",
                frame.len()
            )));
        }
        wire::write_frame(&mut self.write, &frame)
            .await
            .map_err(|e| io(&e))
    }

    async fn finish(&mut self) -> PortResult<()> {
        if std::mem::replace(&mut self.finished, true) || *self.killed.borrow() {
            return Err(PortError::Closed);
        }
        wire::write_fin(&mut self.write).await.map_err(|e| io(&e))
    }
}

impl FrameSource for PushSource {
    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        loop {
            if *self.killed.borrow() {
                return Err(PortError::Closed);
            }
            let unit = tokio::select! {
                unit = wire::read(&mut self.read) => unit.map_err(|e| io(&e))?,
                _ = self.killed.wait_for(|k| *k) => return Err(PortError::Closed),
            };
            match unit {
                Some(Wire::Frame(frame)) => return Ok(Some(frame)),
                Some(Wire::Fin) => return Ok(None),
                None => return Err(PortError::Closed),
                Some(Wire::Close(reason)) => {
                    return Err(PortError::Refused(format!("closed: {reason:?}")));
                }
                Some(Wire::Ping | Wire::Pong) => {}
            }
        }
    }
}

impl Duplex for PushStream {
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

impl SplitDuplex for PushStream {
    type Sink = PushSink;
    type Source = PushSource;

    fn split(self) -> (PushSink, PushSource) {
        (self.sink, self.source)
    }
}
