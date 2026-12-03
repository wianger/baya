//! iroh transport, Hello handshake, Trust Ring verification and host
//! enrollment (design §4).
//!
//! A [`Node`] is one device's endpoint. Every connection it reports has
//! passed the Hello exchange (same `SCHEMA_HASH` on both sides) and the
//! certificate chain checks in both directions, and is closed with
//! [`CloseReason::Revoked`](core_ports::CloseReason::Revoked) the moment a
//! merged CRL revokes its peer. No iroh type appears in this crate's API.

mod enroll;
mod guard;
mod handshake;
mod issue;
mod node;
mod push;
mod stream;
mod transport;
mod trust;

pub use enroll::{
    EnrollError, EnrollListener, Enrolled, TICKET_PREFIX, ticket_addr, ticket_from_text,
    ticket_to_text,
};
pub use guard::Merged;
pub use handshake::{HANDSHAKE_TIMEOUT, HandshakeError};
pub use issue::{RootKey, issue_device, new_cert_id, revoke_device};
pub use node::{Incoming, Network, Node, NodeConfig, NodeError, PeerAddr, device_id};
pub use push::{PushCaller, PushIncoming, PushLink, PushListener, PushResponder};
pub use stream::{Ended, IrohSink, IrohSource, IrohStream};
pub use transport::{IrohTransport, is_local_scope};
pub use trust::{Peer, PeerRole, TrustError, TrustRing};
