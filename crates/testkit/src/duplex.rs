use core_ports::{Duplex, PortError, PortResult};
use core_schema::codec::MAX_FRAME_LEN;
use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

/// One end of an in-memory [`Duplex`].
#[derive(Debug)]
pub struct MemDuplex {
    tx: Option<UnboundedSender<Vec<u8>>>,
    rx: UnboundedReceiver<Vec<u8>>,
}

/// Two connected ends.
#[must_use]
pub fn duplex_pair() -> (MemDuplex, MemDuplex) {
    let (a_tx, b_rx) = unbounded();
    let (b_tx, a_rx) = unbounded();
    (
        MemDuplex {
            tx: Some(a_tx),
            rx: a_rx,
        },
        MemDuplex {
            tx: Some(b_tx),
            rx: b_rx,
        },
    )
}

impl MemDuplex {
    /// Sends without awaiting, for fakes that produce output synchronously.
    pub(crate) fn send_now(&self, frame: Vec<u8>) -> PortResult<()> {
        let tx = self.tx.as_ref().ok_or(PortError::Closed)?;
        tx.unbounded_send(frame).map_err(|_| PortError::Closed)
    }

    /// Takes a frame that has already arrived, if any.
    pub(crate) fn try_recv(&mut self) -> Option<Vec<u8>> {
        self.rx.try_recv().ok()
    }
}

impl Duplex for MemDuplex {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        if frame.len() > MAX_FRAME_LEN {
            return Err(PortError::Refused(format!(
                "frame of {} bytes exceeds {MAX_FRAME_LEN}",
                frame.len()
            )));
        }
        let tx = self.tx.as_ref().ok_or(PortError::Closed)?;
        tx.unbounded_send(frame).map_err(|_| PortError::Closed)
    }

    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        Ok(self.rx.next().await)
    }

    async fn finish(&mut self) -> PortResult<()> {
        self.tx = None;
        Ok(())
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
