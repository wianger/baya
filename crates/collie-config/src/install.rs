//! How a host's programs are installed (design §7, `collie update`): each
//! release in a directory of its own, never changed once it is in place,
//! and one record of which of them runs.
//!
//! ```text
//! <dir>/collie, collied, collie-desktop   launchers: run what active.json names
//! <dir>/active.json                       { version, previous, proven }
//! <dir>/install.lock                      held by whoever changes the above
//! <dir>/versions/<x.y.z>[-<n>]/           collied, acp-worker, collie,
//!                                         collie-desktop, collie-launch, .pin
//! ```
//!
//! A version directory is named for its release, with `-<n>` when the
//! release was installed again (to repair one whose files were damaged
//! while something ran from it).
//!
//! A version is on trial until it is proven: the service's collied runs
//! it, while `collie` and `collie-desktop` still run the version before
//! it, so an update stopped midway is finished (or undone) by the `collie`
//! that started it. Every process run from a version directory holds a
//! shared lock on its `.pin`, and a directory is removed only by whoever
//! can lock that exclusively: no program is taken from under a process
//! still running it.
//!
//! The launchers are installed once, with the first version, and never
//! replaced: what they do here (read `active.json`, pin, run) is
//! permanent.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Which version runs.
pub const MANIFEST: &str = "active.json";
/// The directory of the versions.
pub const VERSIONS: &str = "versions";
/// The lock every process run from a version directory holds, shared.
pub const PIN: &str = ".pin";
/// The lock whoever changes the installation holds.
pub const LOCK: &str = "install.lock";
/// The launcher's own name in a version directory.
pub const LAUNCHER: &str = "collie-launch";
/// The programs a launcher stands in for, by its file name.
pub const LAUNCHED: [&str; 3] = ["collie", "collied", "collie-desktop"];
/// Every program of a version.
pub const PROGRAMS: [&str; 5] = [
    "collied",
    "acp-worker",
    "collie",
    "collie-desktop",
    LAUNCHER,
];

/// `<dir>/active.json`. Versions are named as their directories are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Active {
    /// The version installed last.
    pub version: String,
    /// The version that ran before it, while the last is on trial.
    pub previous: Option<String>,
    /// Whether `version` came up (or there is no service to bring it up);
    /// once it has, `previous` is `None`.
    pub proven: bool,
}

impl Active {
    /// The version `program` runs as: the one installed last, except that
    /// while it is on trial only collied does.
    #[must_use]
    pub fn of(&self, program: &str) -> &str {
        match (&self.previous, self.proven) {
            (Some(previous), false) if program != "collied" => previous,
            _ => &self.version,
        }
    }

    /// The record in the installation `dir`; `None` without one.
    ///
    /// # Errors
    /// It cannot be read, or does not parse.
    pub fn read(dir: &Path) -> io::Result<Option<Self>> {
        match std::fs::read_to_string(dir.join(MANIFEST)) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Replaces the record in `dir` whole.
    ///
    /// # Errors
    /// It cannot be written.
    pub fn write(&self, dir: &Path) -> io::Result<()> {
        use std::io::Write as _;
        let staged = dir.join(format!("{MANIFEST}.{}", std::process::id()));
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        let mut file = File::create(&staged)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&staged, dir.join(MANIFEST))
    }
}

/// The release a version directory named `name` holds.
#[must_use]
pub fn release(name: &str) -> &str {
    name.split_once('-').map_or(name, |(release, _)| release)
}

/// Version `version`'s directory in the installation `dir`.
#[must_use]
pub fn version_dir(dir: &Path, version: &str) -> PathBuf {
    dir.join(VERSIONS).join(version)
}

/// The file `program` is on this platform.
#[must_use]
pub fn exe(program: &str) -> String {
    format!("{program}{}", std::env::consts::EXE_SUFFIX)
}

/// The program `program` runs as in the installation `dir`, pinned.
///
/// # Errors
/// Nothing is installed there, the version is missing, or `active.json`
/// keeps changing.
pub fn resolve(dir: &Path, program: &str) -> io::Result<(PathBuf, Pin)> {
    resolve_racing(dir, program, || {})
}

/// [`resolve`], with `read` called after each first read of the manifest:
/// where an update may come in between.
fn resolve_racing(dir: &Path, program: &str, mut read: impl FnMut()) -> io::Result<(PathBuf, Pin)> {
    for _ in 0..8 {
        let active = Active::read(dir)?;
        read();
        let Some(active) = active else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no version is installed in {}: run collie update",
                    dir.display()
                ),
            ));
        };
        let version = version_dir(dir, active.of(program));
        let pinned = Pin::take(&version);
        // Pinned before it could be removed only if it is still the one:
        // what is removed is never named. Not pinned, it may have been
        // removed after the manifest was read: a new manifest is tried.
        let now = Active::read(dir)?;
        match pinned {
            Ok(pin) if now.as_ref() == Some(&active) => {
                return Ok((version.join(exe(program)), pin));
            }
            Err(e) if now.as_ref() == Some(&active) => return Err(e),
            _ => {}
        }
    }
    Err(io::Error::other(format!(
        "{} keeps changing: try again",
        dir.join(MANIFEST).display()
    )))
}

/// The installation a program at `exe` runs from, and its version: `Some`
/// when it is in `<dir>/versions/<version>/`.
#[must_use]
pub fn installed(exe: &Path) -> Option<(PathBuf, String)> {
    let version_dir = exe.parent()?;
    let versions = version_dir.parent()?;
    if versions.file_name()? != VERSIONS {
        return None;
    }
    let version = version_dir.file_name()?.to_str()?.to_owned();
    Some((versions.parent()?.to_owned(), version))
}

/// Where the launcher tells the program it runs in its place which of
/// its descriptors holds the pin it took (Linux).
pub const PIN_FD: &str = "COLLIE_PIN_FD";

/// Pins the version directory this program runs from, if it runs from
/// one: to be held for as long as it runs. On Linux the pin the launcher
/// passed on is then let go of, so that no child of the program keeps
/// the version pinned after it.
#[must_use]
pub fn pin_self() -> Option<Pin> {
    let exe = std::env::current_exe().ok()?;
    let (dir, version) = installed(&exe)?;
    let pin = Pin::take(&version_dir(&dir, &version)).ok()?;
    #[cfg(target_os = "linux")]
    if let Some(fd) = std::env::var(PIN_FD).ok().and_then(|n| n.parse().ok()) {
        pin.release_passed(fd, &version_dir(&dir, &version));
    }
    Some(pin)
}

/// Runs `path` with `args` in this program's stead, `pin` held until it
/// has pinned its version itself. On Unix it runs in place of this
/// process, the pin's descriptor passed on and named in [`PIN_FD`]; on
/// Windows as a child this process waits for, letting Ctrl+C go to it
/// alone, and ends as it did.
///
/// # Errors
/// It cannot be run. On Unix nothing else returns.
pub fn hand_over(
    path: &Path,
    args: Vec<std::ffi::OsString>,
    pin: Option<Pin>,
) -> io::Result<std::process::ExitCode> {
    let mut command = std::process::Command::new(path);
    command.args(args).env_remove(PIN_FD);
    run(command, pin)
}

#[cfg(unix)]
fn run(mut command: std::process::Command, pin: Option<Pin>) -> io::Result<std::process::ExitCode> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;
    if let Some(pin) = &pin {
        // The lock goes with the descriptor: kept open across exec, it pins
        // the version until the program has pinned it itself, with no
        // moment unpinned; then the program closes it, and no child of its
        // keeps it.
        rustix::io::fcntl_setfd(pin.file(), rustix::io::FdFlags::empty())?;
        command.env(PIN_FD, pin.file().as_raw_fd().to_string());
    }
    let e = command.exec();
    drop(pin);
    Err(e)
}

#[cfg(windows)]
fn run(mut command: std::process::Command, pin: Option<Pin>) -> io::Result<std::process::ExitCode> {
    // Ctrl+C reaches every process on the console: the program answers it,
    // and this one waits for it to end.
    console::ignore_interrupts();
    let status = command.status()?;
    drop(pin);
    Ok(status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map_or(
            std::process::ExitCode::FAILURE,
            std::process::ExitCode::from,
        ))
}

#[cfg(windows)]
mod console {
    #![expect(
        unsafe_code,
        reason = "the console's control handler has no safe wrapper in our dependencies"
    )]

    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::core::BOOL;

    /// Handles every console event by doing nothing, so the default
    /// handler (which ends the process) does not run.
    unsafe extern "system" fn handled(_event: u32) -> BOOL {
        1
    }

    /// Ctrl+C and Ctrl+Break no longer end this process. A handler, not
    /// the "ignore" flag, which the programs it starts would inherit.
    pub(super) fn ignore_interrupts() {
        // SAFETY: `handled` matches PHANDLER_ROUTINE and lives as long as
        // the process; registering it touches no memory of ours.
        let _ = unsafe { SetConsoleCtrlHandler(Some(handled), 1) };
    }
}

/// A shared hold on a version directory: while any is held, the directory
/// stays.
#[derive(Debug)]
pub struct Pin(File);

impl Pin {
    /// Pins the version directory `dir`.
    ///
    /// # Errors
    /// It is not there, or cannot be locked.
    pub fn take(dir: &Path) -> io::Result<Self> {
        if !dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is not there", dir.display()),
            ));
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(PIN))?;
        file.lock_shared()?;
        Ok(Self(file))
    }

    /// The file holding the lock.
    #[must_use]
    pub const fn file(&self) -> &File {
        &self.0
    }

    /// Closes the descriptor `fd` the launcher passed on, its hold now
    /// this pin's: only if it is open on the pin file of `dir`, and not
    /// this pin's own.
    #[cfg(target_os = "linux")]
    fn release_passed(&self, fd: std::os::fd::RawFd, dir: &Path) {
        use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
        use std::os::unix::fs::MetadataExt as _;
        if fd <= 2 || fd == self.0.as_raw_fd() {
            return;
        }
        let (Ok(passed), Ok(pin)) = (
            std::fs::metadata(format!("/proc/self/fd/{fd}")),
            std::fs::metadata(dir.join(PIN)),
        ) else {
            return;
        };
        if (passed.dev(), passed.ino()) != (pin.dev(), pin.ino()) {
            return;
        }
        #[expect(
            unsafe_code,
            reason = "the descriptor is open, on the pin file, and nothing else owns it: \
                      the launcher left it to this program, which has not used it"
        )]
        // SAFETY: as the reason says.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }

    /// Whether no process holds the version directory `dir`; if so, it is
    /// held exclusively until the returned file is dropped, and may be
    /// removed.
    ///
    /// # Errors
    /// The lock file cannot be opened.
    pub fn unheld(dir: &Path) -> io::Result<Option<File>> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(PIN))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pin passed on is let go of once the program holds its own; a
    /// descriptor on another file is left alone.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_pin_passed_on_is_let_go_of_once_the_program_holds_its_own() {
        use std::os::fd::AsRawFd as _;
        let dir = tempfile::tempdir().unwrap();
        let passed = Pin::take(dir.path()).unwrap();
        let other = File::open(dir.path()).unwrap();
        let own = Pin::take(dir.path()).unwrap();
        // What `fd` is open on: tests running beside this one may open
        // files of their own under a number this one closed.
        let on = |fd: i32| std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
        let pin = dir.path().join(PIN).canonicalize().unwrap();
        // Not on the pin file: kept.
        own.release_passed(other.as_raw_fd(), dir.path());
        assert!(on(other.as_raw_fd()).is_some());
        // Its own: kept.
        own.release_passed(own.0.as_raw_fd(), dir.path());
        assert_eq!(on(own.0.as_raw_fd()), Some(pin.clone()));
        // The launcher's: closed. Forgotten here, as the launcher's is.
        let fd = passed.0.as_raw_fd();
        std::mem::forget(passed);
        own.release_passed(fd, dir.path());
        assert_ne!(on(fd), Some(pin));
        // An exclusive hold still fails: the program's own pin holds.
        assert!(Pin::unheld(dir.path()).unwrap().is_none());
    }

    #[test]
    fn a_version_on_trial_runs_collied_alone() {
        let mut active = Active {
            version: "0.2.0".to_owned(),
            previous: Some("0.1.0".to_owned()),
            proven: false,
        };
        assert_eq!(active.of("collied"), "0.2.0");
        assert_eq!(active.of("collie"), "0.1.0");
        assert_eq!(active.of("collie-desktop"), "0.1.0");
        active.proven = true;
        assert_eq!(active.of("collie"), "0.2.0");
        // Nothing before it: the first install runs as it is.
        let first = Active {
            version: "0.1.0".to_owned(),
            previous: None,
            proven: false,
        };
        assert_eq!(first.of("collie"), "0.1.0");
    }

    #[test]
    fn a_version_removed_before_it_was_pinned_is_followed_to_the_next() {
        let tmp = tempfile::tempdir().unwrap();
        let active = |version: &str| Active {
            version: version.to_owned(),
            previous: None,
            proven: true,
        };
        active("0.1.0").write(tmp.path()).unwrap();
        for version in ["0.1.0", "0.2.0"] {
            std::fs::create_dir_all(version_dir(tmp.path(), version)).unwrap();
        }
        // An update activates 0.2.0 and removes 0.1.0 right after the
        // manifest was read.
        let mut update = Some(());
        let (program, _pin) = resolve_racing(tmp.path(), "collie", || {
            if update.take().is_some() {
                active("0.2.0").write(tmp.path()).unwrap();
                std::fs::remove_dir_all(version_dir(tmp.path(), "0.1.0")).unwrap();
            }
        })
        .unwrap();
        assert_eq!(
            program,
            version_dir(tmp.path(), "0.2.0").join(exe("collie"))
        );
    }

    #[test]
    fn a_program_resolves_to_its_version_pinned() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve(tmp.path(), "collie").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        Active {
            version: "0.2.0".to_owned(),
            previous: Some("0.1.0".to_owned()),
            proven: false,
        }
        .write(tmp.path())
        .unwrap();
        // The version before is gone: nothing to run.
        assert!(resolve(tmp.path(), "collie").is_err());
        for version in ["0.1.0", "0.2.0"] {
            std::fs::create_dir_all(version_dir(tmp.path(), version)).unwrap();
        }
        let (program, pin) = resolve(tmp.path(), "collie").unwrap();
        assert_eq!(
            program,
            version_dir(tmp.path(), "0.1.0").join(exe("collie"))
        );
        assert!(
            Pin::unheld(&version_dir(tmp.path(), "0.1.0"))
                .unwrap()
                .is_none()
        );
        drop(pin);
        let (program, _pin) = resolve(tmp.path(), "collied").unwrap();
        assert_eq!(
            program,
            version_dir(tmp.path(), "0.2.0").join(exe("collied"))
        );
    }

    #[test]
    fn the_record_reads_back_and_a_program_knows_its_installation() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(Active::read(tmp.path()).unwrap(), None);
        let active = Active {
            version: "0.2.0".to_owned(),
            previous: None,
            proven: true,
        };
        active.write(tmp.path()).unwrap();
        assert_eq!(Active::read(tmp.path()).unwrap(), Some(active));
        let exe = version_dir(tmp.path(), "0.2.0").join("collied");
        assert_eq!(
            installed(&exe),
            Some((tmp.path().to_owned(), "0.2.0".to_owned()))
        );
        assert_eq!(installed(&tmp.path().join("collied")), None);
    }

    #[test]
    fn a_pinned_version_is_not_free_to_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = version_dir(tmp.path(), "0.1.0");
        assert!(Pin::take(&dir).is_err());
        std::fs::create_dir_all(&dir).unwrap();
        let pin = Pin::take(&dir).unwrap();
        let second = Pin::take(&dir).unwrap();
        assert!(Pin::unheld(&dir).unwrap().is_none());
        drop(pin);
        assert!(Pin::unheld(&dir).unwrap().is_none());
        drop(second);
        let held = Pin::unheld(&dir).unwrap().expect("free");
        // Held exclusively: no one pins it meanwhile.
        assert!(
            std::fs::OpenOptions::new()
                .write(true)
                .open(dir.join(PIN))
                .unwrap()
                .try_lock_shared()
                .is_err()
        );
        drop(held);
    }
}
