//! Stateless push relay (design §6). Hosts of one Trust Ring hand it
//! sealed pushes over iroh (ALPN `cockpit-push`); it hands them to FCM,
//! the only one holding the service account. It keeps its key and the
//! newest CRL, nothing else, and cannot read a push: only the device it is
//! sealed to can.

pub mod config;
pub mod fcm;
pub mod relay;
pub mod store;

pub use relay::{Service, serve};
