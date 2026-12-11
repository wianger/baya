//! Links between Collie devices over the personal Tailnet (design §4).
//!
//! Tailscale carries, encrypts and authenticates; this crate runs plain
//! TCP on top. A link to a peer is four resident connections, one per
//! [`Channel`](core_schema::net::Channel), grouped by a
//! [`ConnEpoch`](core_schema::net::ConnEpoch) and ended as one. Who a peer
//! is comes from the Tailscale LocalAPI (`WhoIs`), and the peer's
//! [`DeviceId`](core_schema::ids::DeviceId) is its stable node ID: this
//! crate is the only place that knows.
//!
//! - Hosts start a [`Tailnet`] node, which listens only
//!   on the device's Tailscale addresses and closes a peer's links within
//!   a second of it losing its place.
//! - Phones, which cannot reach a LocalAPI, [`dial`] and trust the
//!   network's routing.

mod dial;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
mod identity;
mod link;
mod localapi;
mod node;
#[cfg(test)]
mod tests;
mod this_node;
mod wire;

pub use dial::{DialError, DialOptions, dial};
pub use identity::{Peer, TailnetConfig};
pub use link::{LinkConfig, LinkSink, LinkSource, LinkStream, TcpLink};
pub use localapi::ApiError;
pub use localapi::http::default_endpoint;
pub use node::{COLLIE_PORT, Listener, Roster, StartError, Tailnet};
pub use this_node::{Person, ThisNode, this_node};
