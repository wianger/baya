//! Host daemon: Tailnet peers, routing, index, terminals, push, screen.
//!
//! The daemon finds the host's workers, arbitrates their coordination,
//! carries out the session primitives across hosts and serves Ch0 to the
//! Tailnet's clients and hosts: the Inbox, approvals, pushes, the roster.
//! The front serves clients the rest of their links: live tails, history
//! and blobs, terminals.

pub mod arbiter;
pub mod collab;
pub mod config;
pub mod daemon;
pub mod front;
pub mod launch;
pub mod link;
pub mod network;
pub mod push;
