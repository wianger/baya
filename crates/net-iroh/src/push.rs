//! A host's link to the push relay, and the relay's listener (ALPN
//! [`PUSH_ALPN`], design §6; the exchange is described in
//! [`core_schema::push`]).
//!
//! The relay is not in the Trust Ring and presents no certificate: the
//! host dials it by its node key, which the QUIC handshake proves. The
//! relay checks the host's chain against the Root and the CRL it keeps,
//! and a merged CRL closes the connections of the hosts it revokes, as on
//! a [`Node`].

use std::sync::Arc;

use core_ports::{CloseReason, PortError, PortResult};
use core_schema::codec;
use core_schema::frozen::cert::AdminCert;
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{BuildVersion, Hello, MAX_HELLO_LEN, REJECT_MAGIC, Reject};
use core_schema::ids::DeviceId;
use core_schema::push::{PUSH_ALPN, PUSH_SCHEMA_HASH, PushReply, PushRequest};
use iroh::Endpoint;
use iroh::endpoint::{Connection, ReadToEndError, SendStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::guard::{Guard, Merged};
use crate::handshake::{self, HANDSHAKE_TIMEOUT, HandshakeError, ended, exact, fail};
use crate::node::{Network, Node, NodeError, PeerAddr, endpoint, reachable};
use crate::stream::{Ended, IrohStream, code, connection_error};
use crate::trust::{Peer, PeerRole, TrustError, TrustRing};

impl Node {
    /// Dials the push relay at `relay`, whose key pins it, and runs the
    /// push handshake.
    ///
    /// # Errors
    /// The relay cannot be reached, runs another push protocol, or refuses
    /// this host.
    pub async fn connect_push(&self, relay: &PeerAddr) -> Result<PushLink, HandshakeError> {
        let target = relay
            .to_iroh()
            .map_err(|e| HandshakeError::Connection(e.to_string()))?;
        let conn = self
            .endpoint()
            .connect(target, PUSH_ALPN)
            .await
            .map_err(|e| HandshakeError::Connection(e.to_string()))?;
        let hello = Hello {
            schema_hash: PUSH_SCHEMA_HASH,
            ..self.hello().clone()
        };
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, dial(&conn, &hello)).await {
            Ok(Ok(())) => Ok(PushLink { conn }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(fail(&conn, CloseReason::Protocol, HandshakeError::Timeout)),
        }
    }
}

async fn dial(conn: &Connection, hello: &Hello) -> Result<(), HandshakeError> {
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|_| ended(conn, "opening the handshake stream"))?;
    send.write_all(&hello.encode())
        .await
        .map_err(|_| ended(conn, "sending Hello"))?;
    send.finish().map_err(|_| ended(conn, "finishing Hello"))?;
    let answer = match recv.read_to_end(MAX_HELLO_LEN).await {
        Ok(answer) => answer,
        Err(ReadToEndError::TooLong) => {
            return Err(fail(
                conn,
                CloseReason::Protocol,
                HandshakeError::Protocol("the relay's answer is too long".to_owned()),
            ));
        }
        Err(ReadToEndError::Read(_)) => return Err(ended(conn, "reading the relay's answer")),
    };
    if answer.is_empty() {
        return Ok(());
    }
    if !answer.starts_with(&REJECT_MAGIC) {
        return Err(fail(
            conn,
            CloseReason::Protocol,
            HandshakeError::Protocol("the relay answered neither yes nor Reject".to_owned()),
        ));
    }
    let reject =
        exact(&answer, Reject::decode_partial).map_err(|e| fail(conn, CloseReason::Protocol, e))?;
    Err(fail(
        conn,
        CloseReason::VersionMismatch,
        HandshakeError::VersionMismatch {
            peer_version: reject.build_version.as_str().to_owned(),
        },
    ))
}

/// A host's connection to the push relay.
#[derive(Clone, Debug)]
pub struct PushLink {
    conn: Connection,
}

impl PushLink {
    /// One request and its reply, on a stream of their own.
    ///
    /// # Errors
    /// The connection failed, or the reply is not a frame.
    pub async fn call(&self, request: &PushRequest) -> PortResult<PushReply> {
        let (mut send, mut recv) = self
            .conn
            .open_bi()
            .await
            .map_err(|e| connection_error(&e))?;
        IrohStream::write_frame(&mut send, &codec::encode(request)).await?;
        send.finish().map_err(|_| PortError::Closed)?;
        let reply = IrohStream::read_frame(&mut recv)
            .await?
            .ok_or(PortError::Closed)?;
        codec::decode(&reply).map_err(|e| PortError::Corrupt(e.to_string()))
    }

    /// The connection has ended; dial again.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }

    pub fn close(&self) {
        self.conn.close(code(CloseReason::Normal), b"");
    }

    /// Waits for the connection to end.
    pub async fn closed(&self) -> Ended {
        Ended::from_error(&self.conn.closed().await)
    }
}

/// An incoming host, as the relay sees it.
#[derive(Debug)]
pub enum PushIncoming {
    Connected(PushCaller),
    Rejected {
        remote: Option<DeviceId>,
        error: HandshakeError,
    },
}

/// A host connected to the relay.
#[derive(Debug)]
pub struct PushCaller {
    conn: Connection,
    peer: Peer,
}

/// Where the reply to one request goes.
#[derive(Debug)]
pub struct PushResponder {
    send: SendStream,
}

impl PushResponder {
    /// # Errors
    /// The host went away.
    pub async fn reply(mut self, reply: &PushReply) -> PortResult<()> {
        IrohStream::write_frame(&mut self.send, &codec::encode(reply)).await?;
        self.send.finish().map_err(|_| PortError::Closed)
    }
}

impl PushCaller {
    #[must_use]
    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    /// The next request; `None` once the host is gone.
    ///
    /// # Errors
    /// The request is not a frame; the connection is closed with
    /// [`CloseReason::Protocol`].
    pub async fn next(&self) -> PortResult<Option<(PushRequest, PushResponder)>> {
        let Ok((send, mut recv)) = self.conn.accept_bi().await else {
            return Ok(None);
        };
        let request = match IrohStream::read_frame(&mut recv).await {
            Ok(Some(frame)) => codec::decode(&frame).map_err(|e| PortError::Corrupt(e.to_string())),
            Ok(None) => Err(PortError::Corrupt("an empty request".to_owned())),
            Err(e) => Err(e),
        };
        match request {
            Ok(request) => Ok(Some((request, PushResponder { send }))),
            Err(e) => {
                self.close(CloseReason::Protocol);
                Err(e)
            }
        }
    }

    pub fn close(&self, reason: CloseReason) {
        self.conn.close(code(reason), b"");
    }
}

/// The relay's endpoint: it accepts hosts of one Trust Ring on
/// [`PUSH_ALPN`].
#[derive(Debug)]
pub struct PushListener {
    endpoint: Endpoint,
    network: Network,
    guard: Arc<Guard>,
    incoming: tokio::sync::Mutex<mpsc::Receiver<PushIncoming>>,
    acceptor: JoinHandle<()>,
}

impl Drop for PushListener {
    fn drop(&mut self) {
        self.acceptor.abort();
    }
}

/// Incoming hosts not yet taken by [`PushListener::accept`].
const PENDING: usize = 16;

impl PushListener {
    /// Binds the relay's endpoint and starts accepting.
    ///
    /// # Errors
    /// A relay URL is invalid, or binding fails.
    pub async fn bind(
        secret_key: [u8; 32],
        network: Network,
        ring: TrustRing,
        build_version: BuildVersion,
    ) -> Result<Self, NodeError> {
        let endpoint = endpoint(secret_key, &network, vec![PUSH_ALPN.to_vec()]).await?;
        let guard = Guard::new(ring);
        let (tx, rx) = mpsc::channel(PENDING);
        let acceptor = tokio::spawn(accept_loop(
            endpoint.clone(),
            guard.clone(),
            build_version,
            tx,
        ));
        Ok(Self {
            endpoint,
            network,
            guard,
            incoming: tokio::sync::Mutex::new(rx),
            acceptor,
        })
    }

    #[must_use]
    pub fn id(&self) -> DeviceId {
        DeviceId(*self.endpoint.id().as_bytes())
    }

    /// The addresses the relay is reachable at right now.
    #[must_use]
    pub fn addr(&self) -> PeerAddr {
        PeerAddr::from_iroh(&self.endpoint.addr())
    }

    /// Waits until the relay can be reached.
    pub async fn online(&self) {
        reachable(&self.endpoint, &self.network).await;
    }

    /// The next host to connect or fail to; `None` once closed.
    pub async fn accept(&self) -> Option<PushIncoming> {
        self.incoming.lock().await.recv().await
    }

    /// Merges a CRL a host passed on and closes, with
    /// [`CloseReason::Revoked`], the connections of hosts it revokes.
    ///
    /// # Errors
    /// The list does not verify; nothing changed.
    pub fn merge_crl(&self, crl: &Crl, issuers: &[AdminCert]) -> Result<Merged, TrustError> {
        self.guard.merge_crl(crl, issuers)
    }

    /// Whether a host let in earlier is still trusted.
    #[must_use]
    pub fn still_trusted(&self, peer: &Peer) -> bool {
        self.guard.still_trusted(peer)
    }

    /// A copy of the current trust state, for persisting.
    #[must_use]
    pub fn trust(&self) -> TrustRing {
        self.guard.trust()
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

async fn accept_loop(
    endpoint: Endpoint,
    guard: Arc<Guard>,
    build_version: BuildVersion,
    tx: mpsc::Sender<PushIncoming>,
) {
    let build_version = Arc::new(build_version);
    while let Some(incoming) = endpoint.accept().await {
        let guard = guard.clone();
        let build_version = build_version.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            let conn = match incoming.accept() {
                Ok(accepting) => accepting.await.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            let outcome = match conn {
                Ok(conn) => answer(conn, &guard, &build_version).await,
                Err(e) => PushIncoming::Rejected {
                    remote: None,
                    error: HandshakeError::Connection(e),
                },
            };
            let _ = tx.send(outcome).await;
        });
    }
}

async fn answer(
    conn: Connection,
    guard: &Arc<Guard>,
    build_version: &BuildVersion,
) -> PushIncoming {
    let remote = DeviceId(*conn.remote_id().as_bytes());
    let verdict = match tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        answer_inner(&conn, guard, build_version, remote),
    )
    .await
    {
        Ok(verdict) => verdict,
        Err(_) => Err(fail(&conn, CloseReason::Protocol, HandshakeError::Timeout)),
    };
    match verdict {
        Ok(peer) if guard.register(&conn, &peer) => {
            PushIncoming::Connected(PushCaller { conn, peer })
        }
        Ok(_) => PushIncoming::Rejected {
            remote: Some(remote),
            error: HandshakeError::Untrusted(TrustError::RevokedMeanwhile),
        },
        Err(error) => PushIncoming::Rejected {
            remote: Some(remote),
            error,
        },
    }
}

async fn answer_inner(
    conn: &Connection,
    guard: &Guard,
    build_version: &BuildVersion,
    remote: DeviceId,
) -> Result<Peer, HandshakeError> {
    let (mut send, mut recv) = conn
        .accept_bi()
        .await
        .map_err(|_| ended(conn, "accepting the handshake stream"))?;
    let bytes = match recv.read_to_end(MAX_HELLO_LEN).await {
        Ok(bytes) => bytes,
        Err(ReadToEndError::TooLong) => {
            return Err(fail(
                conn,
                CloseReason::Protocol,
                HandshakeError::Protocol("more than a Hello".to_owned()),
            ));
        }
        Err(ReadToEndError::Read(_)) => return Err(ended(conn, "reading Hello")),
    };
    let hello =
        exact(&bytes, Hello::decode_partial).map_err(|e| fail(conn, CloseReason::Protocol, e))?;
    if hello.schema_hash != PUSH_SCHEMA_HASH {
        handshake::reject_as(conn, &mut send, build_version).await;
        return Err(HandshakeError::VersionMismatch {
            peer_version: hello.build_version.as_str().to_owned(),
        });
    }
    let chain = hello.chain().map_err(|e| {
        fail(
            conn,
            CloseReason::Untrusted,
            HandshakeError::Protocol(format!("certificate chain: {e}")),
        )
    })?;
    let verdict =
        guard
            .ring
            .lock()
            .expect("ring lock")
            .verify_chain(&chain, remote, &[PeerRole::Host]);
    let peer = verdict.map_err(|e| fail(conn, CloseReason::Untrusted, e.into()))?;
    send.finish()
        .map_err(|_| ended(conn, "accepting the host"))?;
    Ok(peer)
}
