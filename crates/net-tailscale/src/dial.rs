//! The dialing side of a link (design §4): Ch0 first, bound as the
//! primary, then the other connections the acceptor's [`LinkKind`] names,
//! bound to the epoch it gave.

use std::io;
use std::net::{IpAddr, SocketAddr};

use core_schema::codec;
use core_schema::ids::DeviceId;
use core_schema::net::{Channel, ChannelBind, CloseReason, ConnEpoch, LinkKind, PrimaryReady};
use tokio::net::{TcpSocket, TcpStream};

use crate::link::{LinkConfig, TcpLink};
use crate::wire::{self, HelloError, Wire};

/// Why a link could not be made.
#[derive(Debug, thiserror::Error)]
pub enum DialError {
    #[error("cannot reach the peer: {0}")]
    Io(#[from] io::Error),
    #[error("timed out")]
    Timeout,
    /// The peer runs a build with another schema.
    #[error("the peer runs build {peer}, whose schema differs from this build's")]
    VersionMismatch { peer: String },
    /// The peer closed the connection on purpose, and why.
    #[error("the peer refused the link: {0:?}")]
    Refused(CloseReason),
    /// The peer is not a device this side may link to.
    #[error("the peer is not a Collie {0}")]
    Unauthorized(String),
    #[error("the peer broke the protocol: {0}")]
    Protocol(String),
    /// The network could not say who the peer is.
    #[error(transparent)]
    Api(#[from] crate::localapi::ApiError),
}

impl From<HelloError> for DialError {
    fn from(e: HelloError) -> Self {
        match e {
            HelloError::Io(e) => Self::Io(e),
            HelloError::VersionMismatch(peer) => Self::VersionMismatch { peer },
            HelloError::Malformed(why) => Self::Protocol(why),
        }
    }
}

/// How to dial.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DialOptions {
    /// The local address to dial from; the system picks when `None`.
    pub bind: Option<IpAddr>,
    pub link: LinkConfig,
}

/// Opens one TCP connection and exchanges Hellos.
pub(crate) async fn connect(
    addr: SocketAddr,
    bind: Option<IpAddr>,
    wire_hash: &[u8; 32],
    nodelay: bool,
) -> Result<TcpStream, DialError> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    if let Some(ip) = bind {
        socket.bind(SocketAddr::new(ip, 0))?;
    }
    let mut stream = socket.connect(addr).await?;
    stream.set_nodelay(nodelay)?;
    wire::exchange(&mut stream, wire_hash).await?;
    Ok(stream)
}

async fn bound(
    addr: SocketAddr,
    options: &DialOptions,
    bind: ChannelBind,
    channel: Channel,
) -> Result<TcpStream, DialError> {
    let mut stream = connect(
        addr,
        options.bind,
        &core_schema::WIRE_HASH,
        channel.interactive(),
    )
    .await?;
    wire::write_frame(&mut stream, &codec::encode(&bind)).await?;
    Ok(stream)
}

/// Dials a link to the Collie host at `addr`, trusting the network's
/// routing for who answers. Returns the link, whose
/// [`remote`](core_ports::Transport::remote) is the device the acceptor
/// says it is.
///
/// # Errors
/// See [`DialError`].
pub async fn dial(addr: SocketAddr, options: &DialOptions) -> Result<TcpLink, DialError> {
    let make = async {
        let mut control = bound(addr, options, ChannelBind::Primary, Channel::Control).await?;
        let ready: PrimaryReady = match wire::read(&mut control).await? {
            Some(Wire::Frame(frame)) => codec::decode(&frame)
                .map_err(|e| DialError::Protocol(format!("PrimaryReady: {e}")))?,
            Some(Wire::Close(reason)) => return Err(DialError::Refused(reason)),
            Some(other) => {
                return Err(DialError::Protocol(format!(
                    "{other:?} instead of PrimaryReady"
                )));
            }
            None => return Err(DialError::Protocol("closed before PrimaryReady".to_owned())),
        };
        // The rest at once, each into its place.
        let mut opening = tokio::task::JoinSet::new();
        for (n, &channel) in ready.kind.channels().iter().enumerate().skip(1) {
            let options = *options;
            let bind = ChannelBind::Secondary {
                conn_epoch: ready.conn_epoch,
                channel,
            };
            opening.spawn(async move { (n, bound(addr, &options, bind, channel).await) });
        }
        let mut conns: Vec<Option<TcpStream>> = std::iter::once(Some(control))
            .chain(ready.kind.channels().iter().skip(1).map(|_| None))
            .collect();
        while let Some(joined) = opening.join_next().await {
            let (n, stream) = joined.map_err(|e| DialError::Io(io::Error::other(e)))?;
            conns[n] = Some(stream?);
        }
        let conns = conns.into_iter().flatten().collect();
        Ok::<(DeviceId, ConnEpoch, LinkKind, Vec<TcpStream>), DialError>((
            ready.acceptor,
            ready.conn_epoch,
            ready.kind,
            conns,
        ))
    };
    let (acceptor, epoch, kind, conns) = tokio::time::timeout(
        options.link.connect_timeout + options.link.group_timeout,
        make,
    )
    .await
    .map_err(|_| DialError::Timeout)??;
    Ok(TcpLink::start(acceptor, epoch, kind, conns, options.link))
}
