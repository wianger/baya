//! What every connection carries after its TCP handshake (design §4): the
//! frozen Hello both ways, then `[len u32 BE][payload]` frames.
//!
//! Five length words above [`MAX_FRAME_LEN`] are never lengths: a close
//! marker followed by one [`CloseReason`] byte, a heartbeat ping and its
//! pong, the end of the sender's stream, and a pace marker followed by
//! the heartbeat both sides should keep, in milliseconds as a `u32` BE
//! (0: each its own). The transport consumes them;
//! the application never sees them. Ends are explicit so that a peer that
//! died (its sockets closed by the system) never looks like one that
//! finished.

use std::io;
use std::time::Duration;

use core_schema::codec::{MAX_FRAME_LEN, frame_header};
use core_schema::frozen::hello::{
    BuildVersion, HELLO_MAGIC, Hello, MAX_BUILD_VERSION_LEN, Partial, Reject, RejectReason,
};
use core_schema::net::CloseReason;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

const CLOSE: u32 = 0xFFFF_FFFF;
const PING: u32 = 0xFFFF_FFFE;
const PONG: u32 = 0xFFFF_FFFD;
const FIN: u32 = 0xFFFF_FFFC;
const PACE: u32 = 0xFFFF_FFFB;

/// Frames up to this size go out in one write, header included.
const COALESCE: usize = 16 << 10;

/// One unit read off a connection.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Wire {
    Frame(Vec<u8>),
    /// The sender ended the link on purpose. A code this build does not
    /// know reads as [`CloseReason::Protocol`].
    Close(CloseReason),
    Ping,
    Pong,
    /// The sender will send no more frames on this connection.
    Fin,
    /// The heartbeat the sender keeps from now on, and asks the receiver
    /// to keep; `None` for each its own.
    Pace(Option<Duration>),
}

/// The next unit, or `None` when the byte stream ended at a unit
/// boundary: the connection is gone, not finished.
///
/// # Errors
/// I/O failure, a stream that ends inside a frame, or a length above
/// [`MAX_FRAME_LEN`] that is not a reserved word.
pub(crate) async fn read<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Option<Wire>> {
    let mut word = [0; 4];
    if r.read(&mut word[..1]).await? == 0 {
        return Ok(None);
    }
    r.read_exact(&mut word[1..]).await?;
    Ok(Some(match u32::from_be_bytes(word) {
        CLOSE => {
            let code = r.read_u8().await?;
            Wire::Close(CloseReason::from_code(code).unwrap_or(CloseReason::Protocol))
        }
        PING => Wire::Ping,
        PONG => Wire::Pong,
        FIN => Wire::Fin,
        PACE => Wire::Pace(match r.read_u32().await? {
            0 => None,
            ms => Some(Duration::from_millis(u64::from(ms))),
        }),
        len => {
            let len = len as usize;
            if len > MAX_FRAME_LEN {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("a frame of {len} bytes"),
                ));
            }
            let mut frame = vec![0; len];
            r.read_exact(&mut frame).await?;
            Wire::Frame(frame)
        }
    }))
}

/// Writes one frame.
///
/// # Errors
/// I/O failure, or a frame above [`MAX_FRAME_LEN`] (nothing is written).
pub(crate) async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, frame: &[u8]) -> io::Result<()> {
    let header = frame_header(frame.len())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    if frame.len() <= COALESCE {
        let mut buf = Vec::with_capacity(4 + frame.len());
        buf.extend_from_slice(&header);
        buf.extend_from_slice(frame);
        w.write_all(&buf).await
    } else {
        w.write_all(&header).await?;
        w.write_all(frame).await
    }
}

pub(crate) async fn write_close<W: AsyncWrite + Unpin>(
    w: &mut W,
    reason: CloseReason,
) -> io::Result<()> {
    let mut buf = CLOSE.to_be_bytes().to_vec();
    buf.push(reason.code());
    w.write_all(&buf).await?;
    w.flush().await
}

pub(crate) async fn write_ping<W: AsyncWrite + Unpin>(w: &mut W) -> io::Result<()> {
    w.write_all(&PING.to_be_bytes()).await
}

pub(crate) async fn write_pong<W: AsyncWrite + Unpin>(w: &mut W) -> io::Result<()> {
    w.write_all(&PONG.to_be_bytes()).await
}

/// Writes a pace marker; a heartbeat beyond `u32::MAX` ms is sent as that.
pub(crate) async fn write_pace<W: AsyncWrite + Unpin>(
    w: &mut W,
    every: Option<Duration>,
) -> io::Result<()> {
    let ms = every.map_or(0, |e| {
        u32::try_from(e.as_millis()).unwrap_or(u32::MAX).max(1)
    });
    let mut buf = PACE.to_be_bytes().to_vec();
    buf.extend_from_slice(&ms.to_be_bytes());
    w.write_all(&buf).await
}

pub(crate) async fn write_fin<W: AsyncWrite + Unpin>(w: &mut W) -> io::Result<()> {
    w.write_all(&FIN.to_be_bytes()).await?;
    w.flush().await
}

/// The build version every Hello of this build carries.
pub(crate) fn build_version() -> BuildVersion {
    BuildVersion::new(env!("CARGO_PKG_VERSION")).expect("a short printable version")
}

/// Why the Hello exchange did not end in agreement.
#[derive(Debug, thiserror::Error)]
pub(crate) enum HelloError {
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The peer runs a build with another schema; its version, as it said.
    #[error("the peer runs build {0}, whose schema differs")]
    VersionMismatch(String),
    #[error("malformed Hello: {0}")]
    Malformed(String),
}

/// Sends this build's Hello and reads the peer's. On a schema mismatch it
/// sends a Reject too, best effort, and reports the peer's build.
pub(crate) async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    schema_hash: &[u8; 32],
) -> Result<(), HelloError> {
    let ours = build_version();
    let hello = Hello {
        schema_hash: *schema_hash,
        build_version: ours.clone(),
    };
    stream.write_all(&hello.encode()).await?;
    stream.flush().await?;

    // Exact reads: the bytes after the Hello are the first frame's.
    let mut buf = vec![0; HELLO_MAGIC.len() + 32 + 2];
    stream.read_exact(&mut buf).await?;
    let version_len = usize::from(u16::from_be_bytes([buf[36], buf[37]]));
    if buf[..4] != HELLO_MAGIC || version_len > MAX_BUILD_VERSION_LEN {
        // Let the decoder name what is wrong.
        return Err(match Hello::decode_partial(&buf) {
            Err(e) => HelloError::Malformed(e.to_string()),
            Ok(_) => HelloError::Malformed("an unreadable Hello".to_owned()),
        });
    }
    let start = buf.len();
    buf.resize(start + version_len, 0);
    stream.read_exact(&mut buf[start..]).await?;
    let peer = match Hello::decode_partial(&buf) {
        Ok(Partial::Complete(peer, _)) => peer,
        Ok(Partial::Incomplete) => return Err(HelloError::Malformed("a short Hello".to_owned())),
        Err(e) => return Err(HelloError::Malformed(e.to_string())),
    };
    if peer.schema_hash != *schema_hash {
        let reject = Reject {
            reason: RejectReason::VersionMismatch,
            build_version: ours,
        };
        let _ = stream.write_all(&reject.encode()).await;
        let _ = stream.flush().await;
        return Err(HelloError::VersionMismatch(
            peer.build_version.as_str().to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn units_round_trip_and_a_closed_stream_reads_as_none() {
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        write_frame(&mut a, b"hello").await.unwrap();
        write_frame(&mut a, &[]).await.unwrap();
        write_frame(&mut a, &vec![7; COALESCE + 1]).await.unwrap();
        write_ping(&mut a).await.unwrap();
        write_pong(&mut a).await.unwrap();
        write_fin(&mut a).await.unwrap();
        write_pace(&mut a, Some(Duration::from_secs(120)))
            .await
            .unwrap();
        write_pace(&mut a, None).await.unwrap();
        write_pace(&mut a, Some(Duration::from_secs(u64::MAX)))
            .await
            .unwrap();
        write_close(&mut a, CloseReason::Removed).await.unwrap();
        drop(a);
        assert_eq!(
            read(&mut b).await.unwrap(),
            Some(Wire::Frame(b"hello".to_vec()))
        );
        assert_eq!(read(&mut b).await.unwrap(), Some(Wire::Frame(Vec::new())));
        assert_eq!(
            read(&mut b).await.unwrap(),
            Some(Wire::Frame(vec![7; COALESCE + 1]))
        );
        assert_eq!(read(&mut b).await.unwrap(), Some(Wire::Ping));
        assert_eq!(read(&mut b).await.unwrap(), Some(Wire::Pong));
        assert_eq!(read(&mut b).await.unwrap(), Some(Wire::Fin));
        assert_eq!(
            read(&mut b).await.unwrap(),
            Some(Wire::Pace(Some(Duration::from_secs(120))))
        );
        assert_eq!(read(&mut b).await.unwrap(), Some(Wire::Pace(None)));
        assert_eq!(
            read(&mut b).await.unwrap(),
            Some(Wire::Pace(Some(Duration::from_millis(u64::from(u32::MAX)))))
        );
        assert_eq!(
            read(&mut b).await.unwrap(),
            Some(Wire::Close(CloseReason::Removed))
        );
        assert_eq!(read(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn oversized_and_truncated_frames_fail() {
        let (mut a, mut b) = tokio::io::duplex(64);
        assert!(
            write_frame(&mut a, &vec![0; MAX_FRAME_LEN + 1])
                .await
                .is_err()
        );
        a.write_all(&(u32::try_from(MAX_FRAME_LEN).unwrap() + 1).to_be_bytes())
            .await
            .unwrap();
        assert_eq!(
            read(&mut b).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&[0, 0, 0, 9, 1, 2]).await.unwrap();
        drop(a);
        assert_eq!(
            read(&mut b).await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[tokio::test]
    async fn hello_agrees_or_names_the_peer_build() {
        let (mut left, mut right) = tokio::io::duplex(1024);
        let (ours, theirs) = tokio::join!(
            exchange(&mut left, &[1; 32]),
            exchange(&mut right, &[1; 32])
        );
        ours.unwrap();
        theirs.unwrap();

        let (mut left, mut right) = tokio::io::duplex(1024);
        let (ours, theirs) = tokio::join!(
            exchange(&mut left, &[1; 32]),
            exchange(&mut right, &[2; 32])
        );
        for result in [ours, theirs] {
            match result {
                Err(HelloError::VersionMismatch(version)) => {
                    assert_eq!(version, env!("CARGO_PKG_VERSION"));
                }
                other => panic!("{other:?}"),
            }
        }
        // The Reject follows the Hello.
        let mut rest = [0; 4];
        left.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"COLX");
    }

    #[tokio::test]
    async fn garbage_instead_of_a_hello_is_malformed() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        b.write_all(&[b'G'; 64]).await.unwrap();
        assert!(matches!(
            exchange(&mut a, &[1; 32]).await,
            Err(HelloError::Malformed(_))
        ));
    }
}
