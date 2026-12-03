use core_ports::{Duplex, FrameSink, FrameSource, PortError, PortResult, SplitDuplex};
use core_schema::codec::MAX_FRAME_LEN;
use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

/// One end of an in-memory [`Duplex`].
#[derive(Debug)]
pub struct MemDuplex {
    tx: MemSink,
    rx: MemSource,
}

/// The sending half of a [`MemDuplex`].
#[derive(Debug)]
pub struct MemSink(Option<UnboundedSender<Vec<u8>>>);

/// The receiving half of a [`MemDuplex`].
#[derive(Debug)]
pub struct MemSource(UnboundedReceiver<Vec<u8>>);

/// Two connected ends.
#[must_use]
pub fn duplex_pair() -> (MemDuplex, MemDuplex) {
    let (a_tx, b_rx) = unbounded();
    let (b_tx, a_rx) = unbounded();
    (
        MemDuplex {
            tx: MemSink(Some(a_tx)),
            rx: MemSource(a_rx),
        },
        MemDuplex {
            tx: MemSink(Some(b_tx)),
            rx: MemSource(b_rx),
        },
    )
}

impl FrameSink for MemSink {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        if frame.len() > MAX_FRAME_LEN {
            return Err(PortError::Refused(format!(
                "frame of {} bytes exceeds {MAX_FRAME_LEN}",
                frame.len()
            )));
        }
        let tx = self.0.as_ref().ok_or(PortError::Closed)?;
        tx.unbounded_send(frame).map_err(|_| PortError::Closed)
    }

    async fn finish(&mut self) -> PortResult<()> {
        self.0 = None;
        Ok(())
    }
}

impl FrameSource for MemSource {
    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        Ok(self.0.next().await)
    }
}

impl Duplex for MemDuplex {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        self.tx.send(frame).await
    }

    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        self.rx.recv().await
    }

    async fn finish(&mut self) -> PortResult<()> {
        self.tx.finish().await
    }
}

impl SplitDuplex for MemDuplex {
    type Sink = MemSink;
    type Source = MemSource;

    fn split(self) -> (MemSink, MemSource) {
        (self.tx, self.rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;

    #[test]
    fn frames_flow_both_ways_and_finish_ends_the_stream() {
        block_on(async {
            let (mut a, mut b) = duplex_pair();
            a.send(b"ping".to_vec()).await.unwrap();
            assert_eq!(b.recv().await.unwrap(), Some(b"ping".to_vec()));
            b.send(b"pong".to_vec()).await.unwrap();
            assert_eq!(a.recv().await.unwrap(), Some(b"pong".to_vec()));
            a.finish().await.unwrap();
            assert_eq!(b.recv().await.unwrap(), None);
            assert_eq!(a.send(Vec::new()).await, Err(PortError::Closed));
        });
    }
}
