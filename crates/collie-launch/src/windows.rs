//! The console's interrupts.

#![expect(
    unsafe_code,
    reason = "the console's control handler has no safe wrapper in our dependencies"
)]

use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

/// Ctrl+C and Ctrl+Break no longer end this process.
pub(crate) fn ignore_interrupts() {
    // SAFETY: no handler and TRUE is the documented way to ignore Ctrl+C
    // for this process; it touches no memory of ours.
    let _ = unsafe { SetConsoleCtrlHandler(None, 1) };
}
