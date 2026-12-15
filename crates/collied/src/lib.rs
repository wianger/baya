//! Host daemon: Tailnet peers, routing, index, terminals, screen.
//!
//! The daemon finds the host's workers, arbitrates their coordination,
//! carries out the session primitives across hosts and serves Ch0 to the
//! Tailnet's clients and hosts: the Inbox, approvals, the roster.
//! The front serves clients the rest of their links: live tails, history
//! and blobs, terminals. The remote desktop's virtual screen is the
//! screen actor's.

pub mod arbiter;
pub mod collab;
pub mod daemon;
pub mod front;
pub mod launch;
pub mod link;
pub mod local;
pub mod network;
pub mod screen;
pub mod shells;
