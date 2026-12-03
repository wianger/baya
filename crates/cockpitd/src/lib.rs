//! Host daemon: trust, routing, index, terminals, push, screen.
//!
//! So far (P6): finding the host's workers, arbitrating their
//! coordination, and the session primitives on this host.

pub mod arbiter;
pub mod collab;
pub mod config;
pub mod daemon;
pub mod launch;
pub mod link;
