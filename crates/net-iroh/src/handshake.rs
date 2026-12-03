//! The Hello exchange on the first stream of a connection (design §P1, §4).
//!
//! 1. The dialer opens a stream and sends its Hello, keeping its side open.
//! 2. The acceptor reads exactly one Hello. If the schema hashes differ it
//!    sends a Reject, finishes, waits briefly for the dialer to hang up and
//!    closes with [`CloseReason::VersionMismatch`]. Otherwise it verifies the
//!    dialer's chain (closing with [`CloseReason::Untrusted`] on failure),
//!    then sends its own Hello and finishes.
//! 3. The dialer reads the reply to its end: a Reject becomes
//!    [`HandshakeError::VersionMismatch`]; a Hello is checked the same way.
//!    Accepting it, the dialer finishes its side; that is its verdict.
//! 4. The acceptor treats the dialer's finish as acceptance. A peer that
//!    rejects closes the connection instead.
//!
//! Each side therefore reports a connection only once the other side has
//! verified it too.

use std::sync::Mutex;
use std::time::Duration;

use core_ports::CloseReason;
use core_schema::frozen::hello::{
    BuildVersion, Hello, MAX_HELLO_LEN, Partial, REJECT_MAGIC, Reject, RejectReason,
};
use iroh::endpoint::{Connection, ReadToEndError, RecvStream, SendStream};

use crate::stream::{Ended, code};
use crate::trust::{Peer, PeerRole, TrustError, TrustRing};

/// Bound on the whole exchange.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an acceptor waits for a mismatched dialer to read the Reject.
const REJECT_LINGER: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HandshakeError {
    /// The peer speaks another schema; show "upgrade both sides" with its
    /// build version.
    #[error("the peer runs build {peer_version}, which speaks another protocol version")]
    VersionMismatch { peer_version: String },
    /// This side rejected the peer's certificates.
    #[error("the peer is not trusted: {0}")]
    Untrusted(#[from] TrustError),
    /// The peer closed the connection with this reason.
    #[error("the peer refused the connection: {0:?}")]
    Refused(CloseReason),
    #[error("protocol violation: {0}")]
    Protocol(String),
    #[error("the handshake timed out")]
    Timeout,
    #[error("the connection failed: {0}")]
    Connection(String),
}

impl HandshakeError {
    fn from_ended(ended: Ended, context: &str) -> Self {
        match ended {
            Ended::ByPeer(reason) => Self::Refused(reason),
            Ended::Locally | Ended::Lost => Self::Connection(context.to_owned()),
        }
    }
}

/// This side of a handshake.
pub(crate) struct Local<'a> {
    pub(crate) hello: &'a Hello,
    pub(crate) ring: &'a Mutex<TrustRing>,
    /// Roles this side accepts from the peer.
    pub(crate) allowed: &'a [PeerRole],
}

pub(crate) fn ended(conn: &Connection, context: &str) -> HandshakeError {
    conn.close_reason()
        .map_or(HandshakeError::Connection(context.to_owned()), |e| {
            HandshakeError::from_ended(Ended::from_error(&e), context)
        })
}

pub(crate) fn fail(
    conn: &Connection,
    reason: CloseReason,
    error: HandshakeError,
) -> HandshakeError {
    conn.close(code(reason), b"");
    error
}

/// Checks the peer's Hello after the schema hashes matched.
fn verify(conn: &Connection, local: &Local<'_>, hello: &Hello) -> Result<Peer, HandshakeError> {
    let chain = hello.chain().map_err(|e| {
        fail(
            conn,
            CloseReason::Untrusted,
            HandshakeError::Protocol(format!("certificate chain: {e}")),
        )
    })?;
    let remote = core_schema::ids::DeviceId(*conn.remote_id().as_bytes());
    let verdict =
        local
            .ring
            .lock()
            .expect("trust ring lock")
            .verify_chain(&chain, remote, local.allowed);
    verdict.map_err(|e| fail(conn, CloseReason::Untrusted, e.into()))
}

pub(crate) async fn dial(conn: &Connection, local: &Local<'_>) -> Result<Peer, HandshakeError> {
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, dial_inner(conn, local)).await {
        Ok(result) => result,
        Err(_) => Err(fail(conn, CloseReason::Protocol, HandshakeError::Timeout)),
    }
}

async fn dial_inner(conn: &Connection, local: &Local<'_>) -> Result<Peer, HandshakeError> {
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|_| ended(conn, "opening the handshake stream"))?;
    send.write_all(&local.hello.encode())
        .await
        .map_err(|_| ended(conn, "sending Hello"))?;
    let reply = match recv.read_to_end(MAX_HELLO_LEN).await {
        Ok(reply) => reply,
        Err(ReadToEndError::TooLong) => {
            return Err(fail(
                conn,
                CloseReason::Protocol,
                HandshakeError::Protocol("reply exceeds a Hello".to_owned()),
            ));
        }
        Err(ReadToEndError::Read(_)) => return Err(ended(conn, "reading the reply")),
    };
    if reply.starts_with(&REJECT_MAGIC) {
        let reject = exact(&reply, Reject::decode_partial)
            .map_err(|e| fail(conn, CloseReason::Protocol, e))?;
        let RejectReason::VersionMismatch = reject.reason;
        return Err(fail(
            conn,
            CloseReason::VersionMismatch,
            HandshakeError::VersionMismatch {
                peer_version: reject.build_version.as_str().to_owned(),
            },
        ));
    }
    let hello =
        exact(&reply, Hello::decode_partial).map_err(|e| fail(conn, CloseReason::Protocol, e))?;
    if hello.schema_hash != local.hello.schema_hash {
        return Err(fail(
            conn,
            CloseReason::VersionMismatch,
            HandshakeError::VersionMismatch {
                peer_version: hello.build_version.as_str().to_owned(),
            },
        ));
    }
    let peer = verify(conn, local, &hello)?;
    send.finish()
        .map_err(|_| ended(conn, "finishing the handshake"))?;
    Ok(peer)
}

pub(crate) async fn answer(conn: &Connection, local: &Local<'_>) -> Result<Peer, HandshakeError> {
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, answer_inner(conn, local)).await {
        Ok(result) => result,
        Err(_) => Err(fail(conn, CloseReason::Protocol, HandshakeError::Timeout)),
    }
}

async fn answer_inner(conn: &Connection, local: &Local<'_>) -> Result<Peer, HandshakeError> {
    let (mut send, mut recv) = conn
        .accept_bi()
        .await
        .map_err(|_| ended(conn, "accepting the handshake stream"))?;
    let hello = read_hello(conn, &mut recv).await?;
    if hello.schema_hash != local.hello.schema_hash {
        reject(conn, &mut send, local).await;
        return Err(HandshakeError::VersionMismatch {
            peer_version: hello.build_version.as_str().to_owned(),
        });
    }
    let peer = verify(conn, local, &hello)?;
    send.write_all(&local.hello.encode())
        .await
        .map_err(|_| ended(conn, "sending Hello"))?;
    send.finish()
        .map_err(|_| ended(conn, "finishing the handshake"))?;
    // The dialer's verdict: it finishes its side, or closes.
    match recv.read_to_end(0).await {
        Ok(_) => Ok(peer),
        Err(ReadToEndError::TooLong) => Err(fail(
            conn,
            CloseReason::Protocol,
            HandshakeError::Protocol("bytes after the Hello".to_owned()),
        )),
        Err(ReadToEndError::Read(_)) => Err(ended(conn, "waiting for the dialer's verdict")),
    }
}

/// Reads exactly one Hello from a stream the peer keeps open.
async fn read_hello(conn: &Connection, recv: &mut RecvStream) -> Result<Hello, HandshakeError> {
    let mut buf = Vec::with_capacity(MAX_HELLO_LEN);
    let mut chunk = [0; 1024];
    loop {
        match Hello::decode_partial(&buf) {
            Ok(Partial::Complete(hello, used)) if used == buf.len() => return Ok(hello),
            Ok(Partial::Complete(..)) => {
                return Err(fail(
                    conn,
                    CloseReason::Protocol,
                    HandshakeError::Protocol("bytes after the Hello".to_owned()),
                ));
            }
            Ok(Partial::Incomplete) => {}
            Err(e) => {
                return Err(fail(
                    conn,
                    CloseReason::Protocol,
                    HandshakeError::Protocol(format!("Hello: {e}")),
                ));
            }
        }
        match recv.read(&mut chunk).await {
            Ok(Some(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(None) => {
                return Err(fail(
                    conn,
                    CloseReason::Protocol,
                    HandshakeError::Protocol("stream ended inside the Hello".to_owned()),
                ));
            }
            Err(_) => return Err(ended(conn, "reading Hello")),
        }
    }
}

/// Sends a Reject, lets the dialer read it, then closes.
async fn reject(conn: &Connection, send: &mut SendStream, local: &Local<'_>) {
    reject_as(conn, send, &local.hello.build_version).await;
}

/// Sends a Reject naming `build_version`, lets the dialer read it, then
/// closes.
pub(crate) async fn reject_as(
    conn: &Connection,
    send: &mut SendStream,
    build_version: &BuildVersion,
) {
    let frame = Reject {
        reason: RejectReason::VersionMismatch,
        build_version: build_version.clone(),
    }
    .encode();
    if send.write_all(&frame).await.is_ok() && send.finish().is_ok() {
        let _ = tokio::time::timeout(REJECT_LINGER, conn.closed()).await;
    }
    conn.close(code(CloseReason::VersionMismatch), b"");
}

/// Decodes a frame that must fill `bytes` exactly.
pub(crate) fn exact<T>(
    bytes: &[u8],
    decode: impl FnOnce(&[u8]) -> Result<Partial<T>, core_schema::frozen::FrozenError>,
) -> Result<T, HandshakeError> {
    match decode(bytes) {
        Ok(Partial::Complete(value, used)) if used == bytes.len() => Ok(value),
        Ok(Partial::Complete(..)) => {
            Err(HandshakeError::Protocol("bytes after the frame".to_owned()))
        }
        Ok(Partial::Incomplete) => Err(HandshakeError::Protocol("truncated frame".to_owned())),
        Err(e) => Err(HandshakeError::Protocol(e.to_string())),
    }
}
