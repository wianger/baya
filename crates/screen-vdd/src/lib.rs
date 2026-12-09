//! [`VirtualScreen`](core_ports::VirtualScreen) over the Virtual Display
//! Driver (VirtualDrivers/Virtual-Display-Driver, MIT) on Windows: one
//! virtual monitor, always connected, put on the desktop beside the host's
//! own screens while a stream wants it and taken off after (design §8).
//!
//! The host's own screens are never changed: the virtual monitor is added
//! to the display layout with every other path passed through as it is,
//! and after each change the host's screens are compared with how they
//! were; any difference takes the virtual monitor off again and fails.
//! The driver crashes and restarts itself to reload its settings, and
//! Windows disables it after a few such restarts, so it reloads only to
//! offer a size it does not have yet.

pub mod settings;

#[cfg(windows)]
mod display;
#[cfg(windows)]
mod vdd;

#[cfg(windows)]
pub use vdd::Vdd;
