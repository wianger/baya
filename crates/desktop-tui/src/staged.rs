//! Files the desk saves, published whole: written under a part name of
//! this process's own, made durable, then given a name nothing has. A part
//! that fails goes; one left by a desktop no longer running is reaped.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Parts made by this process, numbered.
static PARTS: AtomicU64 = AtomicU64::new(0);

/// What every part's name ends with.
const PART: &str = ".part";

/// A new part in `dir` (made if missing) for a file about `stem`: named
/// with this process's ID, never one that is there.
///
/// # Errors
/// The folder cannot be made, or the part cannot be opened.
pub fn part(dir: &Path, stem: &str) -> Result<(PathBuf, std::fs::File), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let pid = std::process::id();
    for _ in 0..100 {
        let n = PARTS.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".{stem}.{pid}.{n}{PART}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Err(format!("{}: too many saved at once", dir.display()))
}

/// Gives the whole file `part` a name in `dir` for now, ending in
/// `extension`, that nothing has (linked, never over another), then lets
/// the part go.
///
/// # Errors
/// No name could be taken.
pub fn publish(part: &Path, dir: &Path, extension: &str) -> Result<PathBuf, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    for n in 0..100 {
        let path = dir.join(if n == 0 {
            format!("{now}.{extension}")
        } else {
            format!("{now}-{n}.{extension}")
        });
        match std::fs::hard_link(part, &path) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Err(format!("{}: too many saved at once", dir.display()))
}

/// Saves `text` in a new file in `dir`, named for now, ending in
/// `extension`: its path. Nothing is left of one that fails.
///
/// # Errors
/// It could not be written whole, or named.
pub fn save(dir: &Path, text: &str, extension: &str) -> Result<PathBuf, String> {
    save_with(dir, extension, |file| file.write_all(text.as_bytes()))
}

/// Saves what `write` writes as [`save`] does.
///
/// # Errors
/// `write` failed, or the file could not be made durable or named.
pub fn save_with(
    dir: &Path,
    extension: &str,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<PathBuf, String> {
    let (part, mut file) = part(dir, "save")?;
    let done = write(&mut file)
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("{}: {e}", part.display()));
    drop(file);
    let published = done.and_then(|()| publish(&part, dir, extension));
    if published.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    published
}

/// Removes the parts in `dir` that a desktop no longer running left; the
/// count removed. Those of this process, or of one running, stay.
pub fn reap(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut reaped = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(owner) else {
            continue;
        };
        if pid != std::process::id() && !alive(pid) && std::fs::remove_file(entry.path()).is_ok() {
            reaped += 1;
        }
    }
    reaped
}

/// The process a part's name says made it: `.<stem>.<pid>.<n>.part`.
fn owner(name: &str) -> Option<u32> {
    let rest = name.strip_prefix('.')?.strip_suffix(PART)?;
    let mut fields = rest.rsplitn(3, '.');
    let _n: u64 = fields.next()?.parse().ok()?;
    let pid = fields.next()?.parse().ok()?;
    fields.next()?;
    Some(pid)
}

/// Whether process `pid` runs.
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => true,
        // There, but not this user's to signal.
        Err(e) => e == rustix::io::Errno::PERM,
    }
}

/// Whether process `pid` runs.
#[cfg(windows)]
fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    #[expect(
        unsafe_code,
        reason = "OpenProcess, GetExitCodeProcess and CloseHandle are C calls: the handle \
                  is checked before use and closed once, and the exit code is a local"
    )]
    // SAFETY: as the reason says.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            // Gone, or not this user's: only gone ones are reaped.
            return std::io::Error::last_os_error().raw_os_error()
                != Some(windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER.cast_signed());
        }
        let mut code = 0;
        let ok = GetExitCodeProcess(process, &raw mut code);
        CloseHandle(process);
        ok == 0 || code == STILL_ACTIVE.cast_unsigned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A file saved shows whole under its name, nothing else left.
    #[test]
    fn a_saved_file_is_whole_under_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = save(dir.path(), "all of it", "txt").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "all of it");
        assert_eq!(names(dir.path()).len(), 1);
    }

    /// A write that fails halfway (a disk full) leaves no file at all,
    /// neither named nor part.
    #[test]
    fn a_save_that_fails_halfway_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let failed = save_with(dir.path(), "txt", |file| {
            file.write_all(b"half")?;
            Err(std::io::Error::other("no space left"))
        });
        assert!(failed.unwrap_err().contains("no space left"));
        assert_eq!(names(dir.path()), Vec::<String>::new());
    }

    /// Parts of a desktop no longer running are reaped; this one's stay.
    #[test]
    fn only_the_parts_of_desktops_gone_are_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let (mine, _file) = part(dir.path(), "export").unwrap();
        // A process that has ended: its ID taken from one we waited for.
        let gone = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--help")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = gone.id();
        let _ = gone.wait_with_output();
        let theirs = dir.path().join(format!(".export.{pid}.3.part"));
        std::fs::write(&theirs, "half").unwrap();
        let other = dir.path().join("1700000000000.txt");
        std::fs::write(&other, "kept").unwrap();
        assert_eq!(reap(dir.path()), 1);
        assert!(mine.exists() && other.exists() && !theirs.exists());
    }

    #[test]
    fn a_parts_owner_is_read_from_its_name() {
        assert_eq!(owner(".export.41.7.part"), Some(41));
        assert_eq!(owner(".save.41.0.part"), Some(41));
        assert_eq!(owner("1700000000000.txt"), None);
        assert_eq!(owner(".export.x.7.part"), None);
        assert_eq!(owner(".41.7.part"), None);
    }
}
