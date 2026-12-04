//! `UniFFI` surface for the Android client (design §9): [`CockpitCore`],
//! the process's one core, and [`PushCore`], what pushes need with or
//! without it. The [`engine`] underneath knows nothing of `UniFFI`.

uniffi::setup_scaffolding!();

mod core;
pub mod engine;
mod push;
mod views;

pub use core::{Answer, Attachment, CockpitCore, CoreError, CoreListener, SearchHitView};
pub use push::{PushCore, PushError, PushNotice};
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
