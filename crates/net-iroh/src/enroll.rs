//! Enrolling a host into the Trust Ring (design §4), on its own ALPN.
//!
//! The host shows an [`EnrollTicket`]: its key, addresses and a one-time
//! token. The Admin scans it, dials the host by key (so the host is
//! authenticated by the QUIC handshake) and sends, on one stream:
//! its Hello (frozen; Admin chain), then one frame holding an
//! [`EnrollOffer`], then finishes. The host answers with a Reject when the
//! schema hashes differ, otherwise with one [`EnrollReply`] frame.
//!
//! The host trusts the offered Root key because the token proves the Admin
//! read the ticket off the host's screen. The token is used up only by a
//! successful enrollment.
//!
//! A valid offer is answered only by [`EnrollListener::into_node`], once the
//! host accepts connections on the same endpoint: the Admin dials as soon
//! as it reads `Accepted`, and must find the host ready. A host that drops
//! an [`Enrolled`] instead (it could not persist it, say) leaves the Admin
//! with a lost connection, never a false acceptance.

use std::net::SocketAddr;
use std::time::Duration;

use core_ports::CloseReason;
use core_schema::codec;
use core_schema::frozen::cert::{AdminCert, DeviceCert};
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{
    BuildVersion, CertSlots, Chain, Hello, MAX_HELLO_LEN, Partial, REJECT_MAGIC, Reject,
    RejectReason,
};
use core_schema::ids::DeviceId;
use core_schema::net::{ENROLL_ALPN, EnrollOffer, EnrollReply, EnrollTicket};
use iroh::Endpoint;
use iroh::endpoint::{Connection, SendStream};
use tokio::task::JoinSet;

use crate::handshake::HANDSHAKE_TIMEOUT;
use crate::node::{Network, Node, NodeError, PeerAddr, endpoint, reachable};
use crate::stream::code;
use crate::trust::{PeerRole, TrustRing};

/// Prefix of a ticket's text form.
pub const TICKET_PREFIX: &str = "cockpit-enroll:";
/// How long a host waits for the Admin to read its reply.
const REPLY_LINGER: Duration = Duration::from_secs(3);
/// Upper bound of an enrollment request.
const MAX_REQUEST_LEN: usize = MAX_HELLO_LEN + 4 + codec::MAX_FRAME_LEN;
/// Upper bound of a reply: a Reject or one small frame.
const MAX_REPLY_LEN: usize = MAX_HELLO_LEN;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EnrollError {
    #[error("the peer runs build {peer_version}, which speaks another protocol version")]
    VersionMismatch { peer_version: String },
    #[error("the host refused: {0:?}")]
    Refused(EnrollReply),
    /// What this host answered an attempt it refused.
    #[error("refused the Admin: {0:?}")]
    RefusedAdmin(EnrollReply),
    #[error("only an Admin can enroll a host")]
    NotAdmin,
    #[error("protocol violation: {0}")]
    Protocol(String),
    #[error("timed out")]
    Timeout,
    #[error("the connection failed: {0}")]
    Connection(String),
    #[error("invalid ticket: {0}")]
    Ticket(String),
    /// The listener's endpoint closed: no attempt can come any more.
    #[error("the endpoint closed")]
    Closed,
}

/// Text form of a ticket, for a QR code.
#[must_use]
pub fn ticket_to_text(ticket: &EnrollTicket) -> String {
    let bytes = codec::encode(ticket);
    let mut out = String::with_capacity(TICKET_PREFIX.len() + bytes.len() * 2);
    out.push_str(TICKET_PREFIX);
    for b in bytes {
        out.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
        out.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
    }
    out
}

/// # Errors
/// The text is not a ticket.
pub fn ticket_from_text(text: &str) -> Result<EnrollTicket, EnrollError> {
    let hex = text
        .trim()
        .strip_prefix(TICKET_PREFIX)
        .ok_or_else(|| EnrollError::Ticket(format!("does not start with {TICKET_PREFIX}")))?;
    if hex.len() % 2 != 0 {
        return Err(EnrollError::Ticket("odd number of hex digits".to_owned()));
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        _ => Err(EnrollError::Ticket("not lowercase hex".to_owned())),
    };
    let bytes = hex
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[high, low]| Ok(digit(*high)? << 4 | digit(*low)?))
        .collect::<Result<Vec<u8>, EnrollError>>()?;
    codec::decode(&bytes).map_err(|e| EnrollError::Ticket(e.to_string()))
}

/// Where the ticket says the host is.
///
/// # Errors
/// A direct address does not parse.
pub fn ticket_addr(ticket: &EnrollTicket) -> Result<PeerAddr, EnrollError> {
    let direct = ticket
        .direct
        .iter()
        .map(|a| {
            a.parse::<SocketAddr>()
                .map_err(|_| EnrollError::Ticket(format!("bad address {a}")))
        })
        .collect::<Result<_, _>>()?;
    Ok(PeerAddr {
        id: DeviceId(ticket.host),
        relays: ticket.relays.clone(),
        direct,
    })
}

fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = codec::frame_header(payload.len())
        .expect("enrollment frames are small")
        .to_vec();
    out.extend_from_slice(payload);
    out
}

/// Decodes `[header][postcard T]` filling `bytes` exactly.
fn unframe<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, EnrollError> {
    let (header, payload) = bytes
        .split_first_chunk::<4>()
        .ok_or_else(|| EnrollError::Protocol("truncated frame".to_owned()))?;
    let len = codec::frame_len(*header).map_err(|e| EnrollError::Protocol(e.to_string()))?;
    if payload.len() != len {
        return Err(EnrollError::Protocol(format!(
            "frame announces {len} bytes, carries {}",
            payload.len()
        )));
    }
    codec::decode(payload).map_err(|e| EnrollError::Protocol(e.to_string()))
}

/// A valid enrollment the Admin still waits to hear about: persist it,
/// then pass it to [`EnrollListener::into_node`], within the Admin's
/// [`HANDSHAKE_TIMEOUT`].
#[derive(Debug)]
pub struct Enrolled {
    /// Trust anchor and CRL to persist.
    pub ring: TrustRing,
    /// The host's chain: the enrolling Admin, then its own certificate.
    pub chain: Chain,
    answer: Unanswered,
}

/// The reply stream of a valid enrollment. Dropped unanswered (the host
/// failed to persist), it is reset, never finished: a dropped QUIC send
/// stream would otherwise end cleanly, and the Admin could read that end
/// before the connection's close.
#[derive(Debug)]
struct Unanswered(Option<(Connection, SendStream)>);

impl Unanswered {
    async fn accept(mut self) {
        let (conn, mut send) = self.0.take().expect("answered once");
        // The node is accepting: only now may the Admin dial it. If the
        // Admin is gone, it retries its connection later; the node stands.
        reply(
            &conn,
            &mut send,
            &frame(&codec::encode(&EnrollReply::Accepted)),
        )
        .await;
        conn.close(code(CloseReason::Normal), b"");
    }
}

impl Drop for Unanswered {
    fn drop(&mut self) {
        if let Some((conn, mut send)) = self.0.take() {
            let _ = send.reset(code(CloseReason::Normal));
            conn.close(code(CloseReason::Normal), b"");
        }
    }
}

/// A host waiting to be enrolled.
#[derive(Debug)]
pub struct EnrollListener {
    endpoint: Endpoint,
    network: Network,
    token: [u8; 32],
    label: String,
    build_version: BuildVersion,
    attempts: JoinSet<Result<Enrolled, EnrollError>>,
}

impl EnrollListener {
    /// Starts listening on [`ENROLL_ALPN`] with the host's transport key.
    ///
    /// # Errors
    /// As [`Node::bind`].
    pub async fn bind(
        secret_key: [u8; 32],
        token: [u8; 32],
        label: String,
        build_version: BuildVersion,
        network: &Network,
    ) -> Result<Self, NodeError> {
        Ok(Self {
            endpoint: endpoint(secret_key, network, vec![ENROLL_ALPN.to_vec()]).await?,
            network: network.clone(),
            token,
            label,
            build_version,
            attempts: JoinSet::new(),
        })
    }

    /// The ticket to show, once the endpoint knows its addresses.
    pub async fn ticket(&self) -> EnrollTicket {
        reachable(&self.endpoint, &self.network).await;
        let addr = PeerAddr::from_iroh(&self.endpoint.addr());
        EnrollTicket {
            host: addr.id.0,
            label: self.label.clone(),
            relays: addr.relays,
            direct: addr.direct.iter().map(ToString::to_string).collect(),
            token: self.token,
        }
    }

    /// The outcome of the next enrollment attempt. Attempts run
    /// concurrently; keep calling until one succeeds or the ticket
    /// expires.
    ///
    /// # Errors
    /// Why this attempt failed, or that the endpoint closed.
    pub async fn next(&mut self) -> Result<Enrolled, EnrollError> {
        loop {
            tokio::select! {
                incoming = self.endpoint.accept() => {
                    let Some(incoming) = incoming else {
                        return Err(EnrollError::Closed);
                    };
                    let host = self.endpoint.id();
                    let token = self.token;
                    let version = self.build_version.clone();
                    self.attempts.spawn(async move {
                        let conn = incoming
                            .accept()
                            .map_err(|e| EnrollError::Connection(e.to_string()))?
                            .await
                            .map_err(|e| EnrollError::Connection(e.to_string()))?;
                        let host = DeviceId(*host.as_bytes());
                        let served = tokio::time::timeout(
                            HANDSHAKE_TIMEOUT,
                            serve(&conn, host, token, &version),
                        )
                        .await;
                        served.unwrap_or_else(|_| {
                            conn.close(code(CloseReason::Protocol), b"");
                            Err(EnrollError::Timeout)
                        })
                    });
                }
                Some(done) = self.attempts.join_next() => {
                    return done.map_err(|e| EnrollError::Connection(e.to_string()))?;
                }
            }
        }
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }

    /// Becomes the enrolled host's node on the same endpoint (same port and
    /// addresses, so the Admin reaches it from the ticket it just used),
    /// then tells the Admin it was accepted. Attempts still in flight are
    /// dropped.
    ///
    /// # Errors
    /// [`NodeError::ChainKeyMismatch`] if `enrolled` is not for this key.
    pub async fn into_node(
        self,
        enrolled: Enrolled,
        accept: Vec<PeerRole>,
    ) -> Result<Node, NodeError> {
        let Enrolled {
            ring,
            chain,
            answer,
        } = enrolled;
        let node = Node::start(
            self.endpoint,
            &chain,
            self.build_version,
            accept,
            self.network,
            ring,
        )?;
        answer.accept().await;
        Ok(node)
    }
}

async fn reply(conn: &Connection, send: &mut SendStream, bytes: &[u8]) {
    if send.write_all(bytes).await.is_ok() && send.finish().is_ok() {
        let _ = tokio::time::timeout(REPLY_LINGER, conn.closed()).await;
    }
}

async fn serve(
    conn: &Connection,
    host: DeviceId,
    token: [u8; 32],
    version: &BuildVersion,
) -> Result<Enrolled, EnrollError> {
    let (mut send, mut recv) = conn
        .accept_bi()
        .await
        .map_err(|e| EnrollError::Connection(e.to_string()))?;
    let request = recv
        .read_to_end(MAX_REQUEST_LEN)
        .await
        .map_err(|e| EnrollError::Protocol(e.to_string()))?;
    let (hello, used) = match Hello::decode_partial(&request) {
        Ok(Partial::Complete(hello, used)) => (hello, used),
        Ok(Partial::Incomplete) => return Err(EnrollError::Protocol("truncated Hello".to_owned())),
        Err(e) => return Err(EnrollError::Protocol(e.to_string())),
    };
    if hello.schema_hash != core_schema::SCHEMA_HASH {
        let reject = Reject {
            reason: RejectReason::VersionMismatch,
            build_version: version.clone(),
        };
        reply(conn, &mut send, &reject.encode()).await;
        conn.close(code(CloseReason::VersionMismatch), b"");
        return Err(EnrollError::VersionMismatch {
            peer_version: hello.build_version.as_str().to_owned(),
        });
    }
    let offer: EnrollOffer = unframe(&request[used..])?;
    let remote = DeviceId(*conn.remote_id().as_bytes());
    match check(&hello, &offer, remote, host, token) {
        // Answered by `into_node`, once the host is ready.
        Ok((ring, chain)) => Ok(Enrolled {
            ring,
            chain,
            answer: Unanswered(Some((conn.clone(), send))),
        }),
        Err(refusal) => {
            reply(conn, &mut send, &frame(&codec::encode(&refusal))).await;
            conn.close(code(CloseReason::Normal), b"");
            Err(EnrollError::RefusedAdmin(refusal))
        }
    }
}

/// Validates an offer; the error is what the host answers.
fn check(
    hello: &Hello,
    offer: &EnrollOffer,
    remote: DeviceId,
    host: DeviceId,
    token: [u8; 32],
) -> Result<(TrustRing, Chain), EnrollReply> {
    // Constant time: the token is the only secret here.
    let diff = offer
        .token
        .iter()
        .zip(token)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err(EnrollReply::BadToken);
    }
    let mut ring = TrustRing::new(offer.root_key).map_err(|_| EnrollReply::UntrustedAdmin)?;
    let crl = Crl::decode(&offer.crl).map_err(|_| EnrollReply::BadCrl)?;
    let issuers = offer
        .issuers
        .iter()
        .map(|bytes| AdminCert::decode(bytes))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| EnrollReply::BadCrl)?;
    ring.merge(&crl, &issuers)
        .map_err(|_| EnrollReply::BadCrl)?;
    let admin_chain = hello.chain().map_err(|_| EnrollReply::UntrustedAdmin)?;
    let Chain::Admin(admin) = &admin_chain else {
        return Err(EnrollReply::UntrustedAdmin);
    };
    ring.verify_chain(&admin_chain, remote, &[PeerRole::Admin])
        .map_err(|_| EnrollReply::UntrustedAdmin)?;
    let host_cert = DeviceCert::decode(&offer.host_cert).map_err(|_| EnrollReply::BadHostCert)?;
    let chain = Chain::Device(admin.clone(), host_cert);
    ring.verify_chain(&chain, host, &[PeerRole::Host])
        .map_err(|_| EnrollReply::BadHostCert)?;
    Ok((ring, chain))
}

impl Node {
    /// Enrolls the host behind `ticket`. Only an Admin node can.
    ///
    /// # Errors
    /// This node is not an Admin, the host cannot be reached, runs another
    /// version, or refuses the offer.
    pub async fn enroll(
        &self,
        ticket: &EnrollTicket,
        offer: &EnrollOffer,
    ) -> Result<(), EnrollError> {
        if !matches!(self.hello().certs, CertSlots::One(_)) {
            return Err(EnrollError::NotAdmin);
        }
        let target = ticket_addr(ticket)?
            .to_iroh()
            .map_err(|e| EnrollError::Ticket(e.to_string()))?;
        let conn = self
            .endpoint()
            .connect(target, ENROLL_ALPN)
            .await
            .map_err(|e| EnrollError::Connection(e.to_string()))?;
        let outcome = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            let (mut send, mut recv) = conn
                .open_bi()
                .await
                .map_err(|e| EnrollError::Connection(e.to_string()))?;
            let mut request = self.hello().encode();
            request.extend_from_slice(&frame(&codec::encode(offer)));
            send.write_all(&request)
                .await
                .map_err(|e| EnrollError::Connection(e.to_string()))?;
            send.finish()
                .map_err(|e| EnrollError::Connection(e.to_string()))?;
            recv.read_to_end(MAX_REPLY_LEN)
                .await
                .map_err(|e| EnrollError::Connection(e.to_string()))
        })
        .await
        .unwrap_or(Err(EnrollError::Timeout));
        let result = outcome.and_then(|bytes| {
            if bytes.starts_with(&REJECT_MAGIC) {
                return match Reject::decode_partial(&bytes) {
                    Ok(Partial::Complete(reject, used)) if used == bytes.len() => {
                        Err(EnrollError::VersionMismatch {
                            peer_version: reject.build_version.as_str().to_owned(),
                        })
                    }
                    _ => Err(EnrollError::Protocol("malformed Reject".to_owned())),
                };
            }
            match unframe::<EnrollReply>(&bytes)? {
                EnrollReply::Accepted => Ok(()),
                refusal => Err(EnrollError::Refused(refusal)),
            }
        });
        let reason = match &result {
            Ok(()) | Err(EnrollError::Refused(_)) => CloseReason::Normal,
            Err(EnrollError::VersionMismatch { .. }) => CloseReason::VersionMismatch,
            Err(_) => CloseReason::Protocol,
        };
        conn.close(code(reason), b"");
        result
    }
}
