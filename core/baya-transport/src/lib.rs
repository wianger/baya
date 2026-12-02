//! Shared Rust transport kernel for Baya Host & App.
//!
//! Exports:
//! - RFC 9000 IETF QUIC endpoints via `quinn` + `rustls` (`ring`)
//! - Wire-compatible BayaQUIC v2 ChaCha20-Poly1305 packet AEAD + HKDF derivation
//! - BBRv2-style BDP congestion control + RFC 8899 PLPMTUD + RFC 6479 ReplayWindow
//! - Stable C-ABI FFI symbols (`ffi`) for `dart:ffi` and Node.js native addons

pub mod congestion;
pub mod ffi;
pub mod packet;
pub mod quic_endpoint;
pub mod replay;
