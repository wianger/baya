//! [`Transport`] over a verified iroh connection.

use std::net::IpAddr;
use std::time::Duration;

use core_ports::{Channel, CloseReason, PathInfo, PathKind, PortError, PortResult, Transport};
use core_schema::codec;
use core_schema::ids::DeviceId;
use futures::{Stream, StreamExt as _};
use iroh::TransportAddr;
use iroh::endpoint::{Connection, SendDatagramError};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;

use crate::stream::{Ended, IrohStream, code, connection_error};
use crate::trust::Peer;

/// How long a peer has to send the channel frame of a stream it opened.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Streams opened by the peer and not yet taken by [`Transport::accept`].
const PENDING_STREAMS: usize = 64;

/// A connection whose Hello exchange and certificate chains verified on
/// both sides.
#[derive(Debug)]
pub struct IrohTransport {
    conn: Connection,
    peer: Peer,
    incoming: Mutex<mpsc::Receiver<(Channel, IrohStream)>>,
    acceptor: JoinHandle<()>,
}

impl Drop for IrohTransport {
    fn drop(&mut self) {
        self.acceptor.abort();
    }
}

impl IrohTransport {
    pub(crate) fn new(conn: Connection, peer: Peer) -> Self {
        let (tx, rx) = mpsc::channel(PENDING_STREAMS);
        let acceptor = tokio::spawn(accept_streams(conn.clone(), tx));
        Self {
            conn,
            peer,
            incoming: Mutex::new(rx),
            acceptor,
        }
    }

    /// The verified peer.
    #[must_use]
    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    /// Closes the connection, telling the peer why.
    pub fn close(&self, reason: CloseReason) {
        self.conn.close(code(reason), b"");
    }

    /// Waits until the connection ends and says how.
    pub async fn closed(&self) -> Ended {
        Ended::from_error(&self.conn.closed().await)
    }

    /// The current path, then the path again each time it changes kind
    /// (direct or relay) or scope. Round-trip times drift constantly and
    /// are read from [`Self::path`] instead. Ends with the connection.
    pub fn path_changes(&self) -> impl Stream<Item = PathInfo> + Send + 'static {
        let conn = self.conn.clone();
        let first = path_of(&conn);
        let mut shown = (first.kind, first.local_scope);
        futures::stream::once(futures::future::ready(first)).chain(
            self.conn
                .path_events()
                .map(move |_| path_of(&conn))
                .filter(move |path| {
                    let changed = (path.kind, path.local_scope) != shown;
                    shown = (path.kind, path.local_scope);
                    futures::future::ready(changed)
                }),
        )
    }
}

/// Reads the channel frame of every stream the peer opens, each with its
/// own deadline so one silent stream cannot hold up the others.
async fn accept_streams(conn: Connection, tx: mpsc::Sender<(Channel, IrohStream)>) {
    while let Ok((send, mut recv)) = conn.accept_bi().await {
        let tx = tx.clone();
        let conn = conn.clone();
        tokio::spawn(async move {
            let header =
                tokio::time::timeout(HEADER_TIMEOUT, IrohStream::read_frame(&mut recv)).await;
            let channel = match header {
                Ok(Ok(Some(frame))) => codec::decode::<Channel>(&frame).ok(),
                Ok(Ok(None) | Err(_)) => return,
                Err(_) => None,
            };
            match channel {
                Some(channel) => {
                    let _ = tx.send((channel, IrohStream::new(send, recv))).await;
                }
                None => conn.close(code(CloseReason::Protocol), b"bad channel frame"),
            }
        });
    }
}

/// RFC 1918, IPv6 ULA `fc00::/7` and link-local addresses (design §8).
#[must_use]
pub fn is_local_scope(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
        }
    }
}

fn path_of(conn: &Connection) -> PathInfo {
    let paths = conn.paths();
    let Some(path) = paths.iter().find(iroh::endpoint::Path::is_selected) else {
        // No selected path: report the most conservative one.
        return PathInfo {
            kind: PathKind::Relay,
            rtt: Duration::ZERO,
            local_scope: false,
        };
    };
    let (kind, local_scope) = match path.remote_addr() {
        TransportAddr::Ip(addr) => (PathKind::Direct, is_local_scope(addr.ip())),
        _ => (PathKind::Relay, false),
    };
    PathInfo {
        kind,
        rtt: path.rtt(),
        local_scope,
    }
}

impl Transport for IrohTransport {
    type Stream = IrohStream;

    fn remote(&self) -> DeviceId {
        self.peer.device
    }

    async fn open(&self, channel: Channel) -> PortResult<IrohStream> {
        let (mut send, recv) = self
            .conn
            .open_bi()
            .await
            .map_err(|e| connection_error(&e))?;
        send.set_priority(channel.priority())
            .map_err(|_| PortError::Closed)?;
        IrohStream::write_frame(&mut send, &codec::encode(&channel)).await?;
        Ok(IrohStream::new(send, recv))
    }

    async fn accept(&self) -> PortResult<(Channel, IrohStream)> {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .ok_or(PortError::Closed)
    }

    fn send_datagram(&self, datagram: Vec<u8>) -> PortResult<()> {
        self.conn
            .send_datagram(datagram.into())
            .map_err(|e| match e {
                SendDatagramError::ConnectionLost(e) => connection_error(&e),
                SendDatagramError::TooLarge => PortError::Refused(format!(
                    "datagram exceeds {:?} bytes",
                    self.conn.max_datagram_size()
                )),
                other => PortError::Refused(other.to_string()),
            })
    }

    async fn recv_datagram(&self) -> PortResult<Vec<u8>> {
        self.conn
            .read_datagram()
            .await
            .map(Vec::from)
            .map_err(|e| connection_error(&e))
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.conn.max_datagram_size()
    }

    fn path(&self) -> PathInfo {
        path_of(&self.conn)
    }
}

#[cfg(test)]
mod tests {
    use super::is_local_scope;

    #[test]
    fn local_scope_is_private_ula_and_link_local_only() {
        for local in [
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.0.9",
            "fd00::1",
            "fc12::1",
            "fe80::1",
            "::ffff:192.168.0.2",
        ] {
            assert!(is_local_scope(local.parse().unwrap()), "{local}");
        }
        for public in [
            "8.8.8.8",
            "100.83.50.36",
            "127.0.0.1",
            "2001:db8::1",
            "::1",
            "fec0::1",
        ] {
            assert!(!is_local_scope(public.parse().unwrap()), "{public}");
        }
    }
}
