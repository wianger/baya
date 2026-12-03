use std::sync::{Arc, Mutex};

use core_ports::{Channel, PathInfo, PathKind, PortError, PortResult, Transport};
use core_schema::ids::DeviceId;
use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::lock::Mutex as AsyncMutex;

use crate::duplex::{MemDuplex, duplex_pair};

/// One side of an in-memory connection between two devices.
#[derive(Debug)]
pub struct MemTransport {
    remote: DeviceId,
    streams_out: UnboundedSender<(Channel, MemDuplex)>,
    streams_in: AsyncMutex<UnboundedReceiver<(Channel, MemDuplex)>>,
    datagrams_out: UnboundedSender<Vec<u8>>,
    datagrams_in: AsyncMutex<UnboundedReceiver<Vec<u8>>>,
    shared: Arc<Mutex<Shared>>,
}

#[derive(Debug)]
struct Shared {
    max_datagram: Option<usize>,
    path: PathInfo,
}

impl MemTransport {
    /// A connection between `a` and `b`: the first value is `a`'s side.
    #[must_use]
    pub fn pair(a: DeviceId, b: DeviceId) -> (Self, Self) {
        let shared = Arc::new(Mutex::new(Shared {
            max_datagram: Some(1200),
            path: PathInfo {
                kind: PathKind::Direct,
                rtt: std::time::Duration::from_millis(1),
                local_scope: true,
            },
        }));
        let (a_streams, b_streams_in) = unbounded();
        let (b_streams, a_streams_in) = unbounded();
        let (a_dgrams, b_dgrams_in) = unbounded();
        let (b_dgrams, a_dgrams_in) = unbounded();
        (
            Self {
                remote: b,
                streams_out: a_streams,
                streams_in: AsyncMutex::new(a_streams_in),
                datagrams_out: a_dgrams,
                datagrams_in: AsyncMutex::new(a_dgrams_in),
                shared: shared.clone(),
            },
            Self {
                remote: a,
                streams_out: b_streams,
                streams_in: AsyncMutex::new(b_streams_in),
                datagrams_out: b_dgrams,
                datagrams_in: AsyncMutex::new(b_dgrams_in),
                shared,
            },
        )
    }

    /// Changes the path both sides report, e.g. to simulate falling back to
    /// a relay.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    pub fn set_path(&self, path: PathInfo, max_datagram: Option<usize>) {
        let mut s = self.shared.lock().unwrap();
        s.path = path;
        s.max_datagram = max_datagram;
    }
}

impl Transport for MemTransport {
    type Stream = MemDuplex;

    fn remote(&self) -> DeviceId {
        self.remote
    }

    async fn open(&self, channel: Channel) -> PortResult<MemDuplex> {
        let (mine, theirs) = duplex_pair();
        self.streams_out
            .unbounded_send((channel, theirs))
            .map_err(|_| PortError::Closed)?;
        Ok(mine)
    }

    async fn accept(&self) -> PortResult<(Channel, MemDuplex)> {
        self.streams_in
            .lock()
            .await
            .next()
            .await
            .ok_or(PortError::Closed)
    }

    fn send_datagram(&self, datagram: Vec<u8>) -> PortResult<()> {
        match self.max_datagram_size() {
            None => Err(PortError::Refused("path carries no datagrams".to_owned())),
            Some(max) if datagram.len() > max => {
                Err(PortError::Refused(format!("datagram exceeds {max} bytes")))
            }
            Some(_) => self
                .datagrams_out
                .unbounded_send(datagram)
                .map_err(|_| PortError::Closed),
        }
    }

    async fn recv_datagram(&self) -> PortResult<Vec<u8>> {
        self.datagrams_in
            .lock()
            .await
            .next()
            .await
            .ok_or(PortError::Closed)
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.shared.lock().unwrap().max_datagram
    }

    fn path(&self) -> PathInfo {
        self.shared.lock().unwrap().path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_ports::Duplex as _;
    use core_schema::ids::TermId;
    use futures::executor::block_on;

    #[test]
    fn mem_transport_meets_the_contract() {
        block_on(async {
            let (a, b) = (DeviceId([1; 32]), DeviceId([2; 32]));
            let (phone, host) = MemTransport::pair(a, b);
            crate::contract::transport(&phone, &host, a, b).await;
        });
    }

    #[test]
    fn streams_carry_their_channel_and_datagrams_respect_the_path() {
        block_on(async {
            let (phone, host) = MemTransport::pair(DeviceId([1; 32]), DeviceId([2; 32]));
            assert_eq!(phone.remote(), DeviceId([2; 32]));
            let mut out = phone.open(Channel::Terminal(TermId(4))).await.unwrap();
            let (channel, mut inbound) = host.accept().await.unwrap();
            assert_eq!(channel, Channel::Terminal(TermId(4)));
            out.send(b"keys".to_vec()).await.unwrap();
            assert_eq!(inbound.recv().await.unwrap(), Some(b"keys".to_vec()));

            phone.send_datagram(vec![0; 1200]).unwrap();
            assert_eq!(host.recv_datagram().await.unwrap().len(), 1200);
            assert!(phone.send_datagram(vec![0; 1201]).is_err());
            host.set_path(
                PathInfo {
                    kind: PathKind::Relay,
                    rtt: std::time::Duration::from_millis(80),
                    local_scope: false,
                },
                None,
            );
            assert_eq!(phone.path().kind, PathKind::Relay);
            assert!(phone.send_datagram(vec![0]).is_err());
        });
    }
}
