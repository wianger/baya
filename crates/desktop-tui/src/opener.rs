//! Opening a web link with the system's opener (round M, M7b): only
//! `http` and `https`, given as one argument, never through a shell.

use core_schema::term::MAX_URI;

/// `uri` if it may be opened, else why not.
///
/// # Errors
/// It is not a plain `http` or `https` address.
pub fn checked(uri: &str) -> Result<&str, &'static str> {
    let lower = uri.get(..8).unwrap_or(uri).to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err("Only http and https links are opened: Y copies it.");
    }
    if uri.len() > MAX_URI || uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("That link is not a plain address: Y copies it.");
    }
    Ok(uri)
}

/// Opens `uri`, which [`checked`] let through, waiting for the opener.
///
/// # Errors
/// The opener is missing or says it failed.
#[cfg(unix)]
pub fn open(uri: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let status = Command::new(opener)
        .arg(uri)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("cannot run {opener}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{opener} could not open it ({status})"))
    }
}

/// Opens `uri`, which [`checked`] let through.
///
/// # Errors
/// Windows says it could not.
#[cfg(windows)]
pub fn open(uri: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(uri));
    #[expect(
        unsafe_code,
        reason = "ShellExecuteW is a C call: its strings are NUL-terminated and outlive it, \
                  and the rest are null, as it allows"
    )]
    // SAFETY: as the reason says.
    let done = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Above 32 is success; anything else an error code.
    if done as usize > 32 {
        Ok(())
    } else {
        Err(format!(
            "Windows could not open it (error {})",
            done as usize
        ))
    }
}
