//! The console's interrupts.

#![expect(
    unsafe_code,
    reason = "the console's control handler has no safe wrapper in our dependencies"
)]

use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::core::BOOL;

/// Handles every console event by doing nothing, so the default handler
/// (which ends the process) does not run.
unsafe extern "system" fn handled(_event: u32) -> BOOL {
    1
}

/// Ctrl+C and Ctrl+Break no longer end this process. A handler, not the
/// "ignore" flag, which the programs it starts would inherit.
pub(crate) fn ignore_interrupts() {
    // SAFETY: `handled` matches PHANDLER_ROUTINE and lives as long as the
    // process; registering it touches no memory of ours.
    let _ = unsafe { SetConsoleCtrlHandler(Some(handled), 1) };
}
