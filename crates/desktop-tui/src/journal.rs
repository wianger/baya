//! The one writer of what the desk keeps ([`crate::kept`]): it writes the
//! newest copy handed to it, never two at once, and tells each copy it
//! wrote or could not, in order. Typing never waits on the disk; what is
//! sent goes only once a copy holding it is written, and closing waits a
//! moment for the last.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::watch;

use crate::kept::{self, Kept};

/// How long closing waits for the last copy to be written.
pub const LAST_WAIT: Duration = Duration::from_secs(2);

/// After a copy could not be written, when it is tried again unasked;
/// after these, only a change tries again.
const RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(5)];

/// What became of a copy: written, or why not.
pub type Written = Result<(), String>;

#[derive(Debug)]
pub struct Journal {
    /// The newest copy and its revision, for the writer.
    keep: watch::Sender<(u64, Kept)>,
    /// The revision written or tried last, and what came of it; 0 is what
    /// was read at the start.
    written: watch::Receiver<(u64, Written)>,
    last: Kept,
    rev: u64,
}

impl Journal {
    /// The writer for `root`, holding `kept` (read from there): `told`
    /// hears what came of each copy it wrote, in order.
    #[must_use]
    pub fn spawn(root: PathBuf, kept: Kept, told: impl Fn(u64, Written) + Send + 'static) -> Self {
        let (keep, mut to_keep) = watch::channel((0, kept.clone()));
        let (wrote, written) = watch::channel((0, Ok(())));
        tokio::spawn(async move {
            let mut failures = 0;
            loop {
                let again = (failures > 0).then(|| RETRIES.get(failures - 1)).flatten();
                let go = match again {
                    Some(after) => tokio::select! {
                        changed = to_keep.changed() => changed.is_ok(),
                        () = tokio::time::sleep(*after) => true,
                    },
                    None => to_keep.changed().await.is_ok(),
                };
                if !go {
                    return;
                }
                let (rev, kept) = to_keep.borrow_and_update().clone();
                let root = root.clone();
                let result =
                    match tokio::task::spawn_blocking(move || kept::write(&root, &kept)).await {
                        Ok(result) => result,
                        Err(e) => Err(e.to_string()),
                    };
                failures = if result.is_ok() { 0 } else { failures + 1 };
                let _ = wrote.send_replace((rev, result.clone()));
                told(rev, result);
            }
        });
        Self {
            keep,
            written,
            last: kept,
            rev: 0,
        }
    }

    /// Hands `kept` to the writer if it changed: the revision holding it.
    pub fn keep(&mut self, kept: Kept) -> u64 {
        if kept != self.last {
            self.rev += 1;
            self.last = kept.clone();
            let _ = self.keep.send((self.rev, kept));
        }
        self.rev
    }

    /// Hands over `kept`, written afresh even if unchanged, and waits at
    /// most `within` for what came of it.
    ///
    /// # Errors
    /// It could not be written, or was not within `within`.
    pub async fn flush(&mut self, kept: Kept, within: Duration) -> Written {
        let rev = self.keep(kept.clone());
        // Tried again: the copy of this revision may have failed before.
        self.keep.send_replace((rev, kept));
        let mut written = self.written.clone();
        written.mark_unchanged();
        let waited = tokio::time::timeout(within, async {
            loop {
                if written.changed().await.is_err() {
                    return Err("the desk's writer stopped".to_owned());
                }
                let (at, result) = written.borrow_and_update().clone();
                if at >= rev {
                    return result;
                }
            }
        })
        .await;
        match waited {
            Ok(result) => result,
            Err(_) => Err(format!(
                "what the desk keeps was not written within {} ms",
                within.as_millis()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Draft;
    use crate::kept::Typed;
    use core_schema::ids::SessionId;

    fn holding(text: &str) -> Kept {
        Kept {
            sessions: vec![(
                SessionId([1; 16]),
                Typed {
                    draft: Draft {
                        text: text.to_owned(),
                        mentions: Vec::new(),
                    },
                    sending: Vec::new(),
                },
            )],
            ..Kept::default()
        }
    }

    #[tokio::test]
    async fn the_last_copy_handed_over_is_the_one_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::spawn(dir.path().to_owned(), Kept::default(), |_, _| {});
        for n in 0..50 {
            journal.keep(holding(&n.to_string()));
        }
        journal
            .flush(holding("last"), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(kept::read(dir.path()), Ok(holding("last")));
        let leftovers: Vec<_> = std::fs::read_dir(kept::path(dir.path()).parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".new"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn each_copy_is_told_in_order_and_a_failed_one_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        // Its folder is a file: nothing can be written under it.
        std::fs::write(dir.path().join("desktop"), b"").unwrap();
        let (said, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let mut journal = Journal::spawn(dir.path().to_owned(), Kept::default(), move |rev, w| {
            let _ = said.send((rev, w.is_ok()));
        });
        let rev = journal.keep(holding("lost"));
        assert_eq!(heard.recv().await, Some((rev, false)));
        // The folder can be written now: tried again unasked, it is.
        std::fs::remove_file(dir.path().join("desktop")).unwrap();
        let again = tokio::time::timeout(Duration::from_secs(4), heard.recv()).await;
        assert_eq!(again.unwrap(), Some((rev, true)));
        assert_eq!(kept::read(dir.path()), Ok(holding("lost")));
    }

    #[tokio::test]
    async fn a_last_copy_that_cannot_be_written_says_so() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("desktop"), b"").unwrap();
        let mut journal = Journal::spawn(dir.path().to_owned(), Kept::default(), |_, _| {});
        let flushed = journal.flush(holding("lost"), Duration::from_secs(2)).await;
        assert!(flushed.is_err_and(|why| !why.contains("within")));
    }
}
