//! Host daemon: Tailnet peers, routing, index, terminals, push, screen.
//!
//! So far (P6): finding the host's workers, arbitrating their
//! coordination, the session primitives across hosts, and serving the
//! Tailnet's clients and hosts: approvals, pushes, the roster.

pub mod arbiter;
pub mod collab;
pub mod config;
pub mod daemon;
pub mod launch;
pub mod link;
pub mod network;
pub mod push;
