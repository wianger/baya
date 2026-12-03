//! Host daemon: trust, routing, index, terminals, push, screen.
//!
//! So far (P6): finding the host's workers, arbitrating their
//! coordination, the session primitives on this host, enrollment, and
//! serving peers: approvals and CRL gossip.

pub mod arbiter;
pub mod collab;
pub mod config;
pub mod daemon;
pub mod launch;
pub mod link;
pub mod network;
pub mod push;
