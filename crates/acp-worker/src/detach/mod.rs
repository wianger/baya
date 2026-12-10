//! The worker runs on its own (design §6): out of the session and process
//! tree of whoever started it, so closing a terminal or killing cockpitd
//! leaves it running; its agent, on the other hand, ends with it.
//!
//! - Linux: a new session (`setsid`), no controlling terminal. The agent
//!   reads its stdin from the worker, and every ACP agent exits when that
//!   pipe closes, which the kernel does when the worker dies.
//! - Windows: a Job Object that kills every process in it when its last
//!   handle closes, which the worker holds until it exits. The launcher
//!   starts the worker with `DETACHED_PROCESS`, out of its own job when the
//!   job allows it.

#[cfg(windows)]
mod windows;

/// Detaches this process; call before starting anything.
///
/// # Errors
/// The OS refuses.
#[cfg(unix)]
pub fn detach() -> std::io::Result<()> {
    match rustix::process::setsid() {
        // PERM: already a session leader, detached by whoever started it.
        Ok(_) | Err(rustix::io::Errno::PERM) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(windows)]
pub use windows::detach;
