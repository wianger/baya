//! A panic the desktop meets is kept: after the screen is given back, its
//! message, where it happened and the backtrace are added to
//! `<root>/logs/desktop.log`, and `desktop.panicked` beside it says so.
//! The next start says it in the troubles strip, and the marker goes once
//! that notice has been painted whole, not before: a desk too small to show
//! it says it again next time.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::model::Painted;

/// How much of the log each start keeps: the newest, from a line's start.
pub const KEEP: u64 = 1 << 20;

/// What the desk says when the run before it panicked.
pub const NOTICE: &str = "the previous run logged a panic: see logs/desktop.log";

/// Where a host's desktop keeps its panics.
#[derive(Clone, Debug)]
pub struct Crashes {
    log: PathBuf,
    marker: PathBuf,
}

impl Crashes {
    #[must_use]
    pub fn under(root: &Path) -> Self {
        let logs = root.join("logs");
        Self {
            log: logs.join("desktop.log"),
            marker: logs.join("desktop.panicked"),
        }
    }

    #[must_use]
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// Each panic from now on is kept, after the hooks set before this
    /// one have run: the screen is restored first, whatever is written.
    pub fn install(&self) {
        let crashes = self.clone();
        let earlier = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            earlier(info);
            crashes.record(info);
        }));
    }

    /// Writes what `info` says. Nothing here may fail or panic: a panic in
    /// a panic hook aborts, and the desk is already going.
    fn record(&self, info: &std::panic::PanicHookInfo<'_>) {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let thread = std::thread::current();
        let text = format!(
            "--- panic at {at} ms since the epoch, thread {}, collie-desktop {}\n{}\nat {}\n{}\n",
            thread.name().unwrap_or("unnamed"),
            env!("CARGO_PKG_VERSION"),
            info.payload_as_str().unwrap_or("(not a string)"),
            info.location()
                .map_or_else(|| "an unknown place".to_owned(), ToString::to_string),
            std::backtrace::Backtrace::force_capture(),
        );
        if let Some(logs) = self.log.parent() {
            let _ = std::fs::create_dir_all(logs);
        }
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
        {
            let _ = log.write_all(text.as_bytes());
            let _ = log.sync_all();
        }
        // Only after the log has it: a marker points at what is there.
        let _ = std::fs::write(&self.marker, b"");
    }

    /// At a start: the log is cut to its newest [`KEEP`] bytes, and
    /// whether a run before this one panicked is told.
    #[must_use]
    pub fn previous(&self) -> bool {
        trim(&self.log, KEEP);
        self.marker.exists()
    }

    /// The frame `painted` showed the notice whole: it was said, and its
    /// marker goes. Whether it went.
    #[must_use]
    pub fn noticed(&self, painted: &Painted) -> bool {
        let shown = painted.strip.as_deref() == Some(NOTICE);
        if shown {
            let _ = std::fs::remove_file(&self.marker);
        }
        shown
    }
}

/// `log` keeps only its last `keep` bytes, from the first whole line in
/// them; one shorter is left as it is. Written aside and moved over it,
/// so a log is whole whenever it is read.
fn trim(log: &Path, keep: u64) {
    use std::io::{Read as _, Seek as _};
    let Ok(mut file) = std::fs::File::open(log) else {
        return;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return;
    };
    if len <= keep {
        return;
    }
    let mut tail = Vec::new();
    if file.seek(std::io::SeekFrom::Start(len - keep)).is_err()
        || file.read_to_end(&mut tail).is_err()
    {
        return;
    }
    drop(file);
    let from = tail
        .iter()
        .position(|b| *b == b'\n')
        .map_or(tail.len(), |n| n + 1);
    let aside = log.with_extension("log.trim");
    if std::fs::write(&aside, &tail[from..]).is_err() || std::fs::rename(&aside, log).is_err() {
        let _ = std::fs::remove_file(&aside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_log_keeps_its_newest_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("desktop.log");
        let lines = (0..100).fold(String::new(), |mut lines, n| {
            use std::fmt::Write as _;
            let _ = writeln!(lines, "line {n:03}");
            lines
        });
        std::fs::write(&log, &lines).unwrap();
        trim(&log, 25);
        // 25 bytes from the end start inside a line: from the next one.
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "line 098\nline 099\n"
        );
        trim(&log, 1000);
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "line 098\nline 099\n"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "nothing left aside"
        );
    }
}
