//! `collie-launch`: installed as `collie`, `collied` and `collie-desktop`
//! in a host's program directory, it runs the version of that program
//! `active.json` names (design §7, `collie update`), holding the version
//! directory's pin for as long as the program runs.
//!
//! Installed once and never replaced, so what it does is kept to the
//! least: find its name, resolve, run. Linux runs the program in its place
//! (systemd sees collied itself), the pin's descriptor passed on and
//! named in `COLLIE_PIN_FD`, for the program to close once it holds its
//! own; Windows runs it and waits, its exit code passed back.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode};

use collie_config::install::{self, LAUNCHED, Pin};

#[cfg(windows)]
mod windows;

fn fail(message: &str) -> ExitCode {
    #[expect(clippy::print_stderr, reason = "a command-line program's error")]
    {
        eprintln!("collie: {message}");
    }
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => return fail(&format!("cannot find this program: {e}")),
    };
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let name = exe
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let (Some(program), Some(dir)) = (LAUNCHED.iter().find(|p| **p == name), exe.parent()) else {
        // As it is shipped, in a version directory.
        if args == ["--version"] {
            #[expect(clippy::print_stdout, reason = "what --version prints")]
            {
                println!("{} {}", install::LAUNCHER, env!("CARGO_PKG_VERSION"));
            }
            return ExitCode::SUCCESS;
        }
        return fail(&format!(
            "{} is installed by collie update as {}",
            install::LAUNCHER,
            LAUNCHED.join(", ")
        ));
    };
    match install::resolve(dir, program) {
        Ok((path, pin)) => run(&path, args, pin),
        Err(e) => fail(&e.to_string()),
    }
}

/// Runs `path` in place of this process, still pinned.
#[cfg(unix)]
fn run(path: &Path, args: Vec<OsString>, pin: Pin) -> ExitCode {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;
    // The lock goes with the descriptor: kept open across exec, it pins
    // the version until the program has pinned it itself, with no moment
    // unpinned; then the program closes it, and no child of its keeps it.
    if let Err(e) = rustix::io::fcntl_setfd(pin.file(), rustix::io::FdFlags::empty()) {
        return fail(&format!("cannot keep {} pinned: {e}", path.display()));
    }
    let e = Command::new(path)
        .args(args)
        .env(install::PIN_FD, pin.file().as_raw_fd().to_string())
        .exec();
    drop(pin);
    fail(&format!("cannot run {}: {e}", path.display()))
}

/// Runs `path`, pinned meanwhile, and ends as it did.
#[cfg(windows)]
fn run(path: &Path, args: Vec<OsString>, pin: Pin) -> ExitCode {
    // Ctrl+C reaches every process on the console: the program answers it,
    // and this one waits for it to end.
    windows::ignore_interrupts();
    let status = match Command::new(path).args(args).status() {
        Ok(status) => status,
        Err(e) => return fail(&format!("cannot run {}: {e}", path.display())),
    };
    drop(pin);
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from)
}
