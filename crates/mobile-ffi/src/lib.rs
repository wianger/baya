//! `UniFFI` surface for the Android client (design §9): [`CockpitCore`],
//! the process's one core, and [`PushCore`], what pushes need with or
//! without it. The [`engine`] underneath knows nothing of `UniFFI`.

uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
mod android;
mod core;
pub mod engine;
mod keys;
mod push;
mod terminal;
mod views;

pub use core::{
    Answer, Attachment, CockpitCore, CoreError, CoreListener, SearchHitView, reset_hosts,
};
pub use keys::{KeyView, ModsView};
pub use push::{PushCore, PushError, PushNotice};
pub use terminal::{
    BackendView, FailureView, GridSize, RenderDiagnostics, RenderSettings, TerminalError,
    TerminalListener, TerminalView, ThemeView, set_terminal_fonts,
};
pub use views::{
    ApprovalOptionView, ApprovalView, BlockView, EntryView, HostView, LivenessView, PhaseView,
    PlanItemView, PushView, QueuedPromptView, SessionPatch, SessionRow, TermView, TimelineEntry,
    ToolOutputView, UnreachedView,
};

/// Version of the Rust core linked into the app, shown on the diagnostics page.
#[uniffi::export]
#[must_use]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}
