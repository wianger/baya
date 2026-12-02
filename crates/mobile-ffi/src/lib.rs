//! `UniFFI` surface for the Android client.

uniffi::setup_scaffolding!();

/// Version of the Rust core linked into the app, shown on the diagnostics page.
#[uniffi::export]
#[must_use]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}
