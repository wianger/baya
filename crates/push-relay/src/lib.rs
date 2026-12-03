//! Stateless push relay (design §6). Cockpit hosts of the Tailnet hand it
//! sealed pushes over one framed TCP connection each; it hands them to
//! FCM, the only one holding the service account. It keeps nothing, and
//! cannot read a push: only the device it is sealed to can.

pub mod config;
pub mod fcm;
pub mod relay;

pub use relay::{Service, serve};
