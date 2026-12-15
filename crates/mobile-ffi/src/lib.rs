//! `UniFFI` surface for the Android client (design §9): [`CollieCore`],
//! the process's one core. The [`engine`] underneath knows nothing of
//! `UniFFI`.

uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
mod android;
mod core;
pub mod engine;
mod files;
mod highlight;
mod keys;
mod runs;
mod terminal;
mod views;

pub use core::{
    Answer, Attachment, CollieCore, CoreError, CoreListener, SearchHitView, new_prompt_id,
    reset_hosts,
};
pub use files::{
    FileContent, FileHitView, FileRefArg, FileSourceArg, FileView, FilesView, MentionArg,
};
pub use highlight::{CodeClass, CodeSpan, highlight_code, highlight_file};
pub use keys::{KeyView, ModsView};
pub use runs::{
    ComparedView, DiffView, MemberSummaryView, RunAgentArg, RunMemberRef, RunMemberView,
    RunSummaryView, RunView, StageView, max_run_members,
};
pub use terminal::{
    BackendView, FailureView, GridSize, RenderDiagnostics, RenderSettings, TerminalError,
    TerminalListener, TerminalView, ThemeView, set_terminal_fonts,
};
pub use views::{
    ApprovalOptionView, ApprovalView, BlockView, EntryView, HostView, LivenessView, LocationView,
    PhaseView, PlanItemView, QueuedPromptView, SessionPatch, SessionRow, TermView, TimelineEntry,
    ToolOutputView, UnreachedView,
};

/// Version of the Rust core linked into the app, shown on the diagnostics page.
#[uniffi::export]
#[must_use]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}
