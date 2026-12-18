//! The one writer of what the desk keeps ([`crate::kept`]): it writes the
//! newest copy handed to it, never two at once, and says which it wrote
//! last. Typing never waits on the disk; what is sent waits a moment for
//! the copy that holds it, and closing waits for the last.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::watch;

use crate::kept::{self, Kept};

/// How long closing waits for the last copy to be written.
pub const LAST_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct Journal {
    /// The newest copy and its revision, for the writer.
    keep: watch::Sender<(u64, Kept)>,
    /// The revision written last; 0 is what was read at the start.
    written: watch::Receiver<u64>,
    last: Kept,
    rev: u64,
}

impl Journal {
    /// The writer for `root`, holding `kept` (read from there); `trouble`
    /// hears of a copy that could not be written.
    #[must_use]
    pub fn spawn(root: PathBuf, kept: Kept, trouble: impl Fn(String) + Send + 'static) -> Self {
        let (keep, mut to_keep) = watch::channel((0, kept.clone()));
        let (wrote, written) = watch::channel(0);
        tokio::spawn(async move {
            while to_keep.changed().await.is_ok() {
                let (rev, kept) = to_keep.borrow_and_update().clone();
                let root = root.clone();
                match tokio::task::spawn_blocking(move || kept::write(&root, &kept)).await {
                    Ok(Ok(())) => {
                        wrote.send_replace(rev);
                    }
                    Ok(Err(why)) => trouble(why),
                    Err(e) => trouble(e.to_string()),
                }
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

    /// The revision written last, as it changes.
    #[must_use]
    pub fn written(&self) -> watch::Receiver<u64> {
        self.written.clone()
    }

    /// Hands over `kept` and waits, at most `within`, for it to be written.
    ///
    /// # Errors
    /// It was not written in time, or could not be.
    pub async fn flush(&mut self, kept: Kept, within: Duration) -> Result<(), String> {
        let rev = self.keep(kept);
        let mut written = self.written.clone();
        match tokio::time::timeout(within, written.wait_for(|w| *w >= rev)).await {
            Ok(Ok(_)) => Ok(()),
            _ => Err(format!(
                "what the desk keeps was not written within {} ms",
                within.as_millis()
            )),
        }
    }
}

/// Waits, at most [`LAST_WAIT`], until `written` reaches `rev`.
pub async fn written_by(mut written: watch::Receiver<u64>, rev: u64) {
    let _ = tokio::time::timeout(LAST_WAIT, written.wait_for(|w| *w >= rev)).await;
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
        let mut journal = Journal::spawn(dir.path().to_owned(), Kept::default(), |_| {});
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
    async fn a_copy_that_cannot_be_written_is_said_and_not_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        // Its folder is a file: nothing can be written under it.
        std::fs::write(dir.path().join("desktop"), b"").unwrap();
        let (said, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let mut journal = Journal::spawn(dir.path().to_owned(), Kept::default(), move |why| {
            let _ = said.send(why);
        });
        let flushed = journal
            .flush(holding("lost"), Duration::from_millis(200))
            .await;
        assert!(flushed.is_err());
        assert!(heard.recv().await.is_some());
    }
}
