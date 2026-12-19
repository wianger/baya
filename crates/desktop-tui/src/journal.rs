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

/// A copy handed to the writer: its revision, which handing over it was
/// (a revision handed over again is written again), and the copy.
type Handed = (u64, u64, Kept);

#[derive(Debug)]
pub struct Journal {
    /// The newest copy handed over, for the writer.
    keep: watch::Sender<Handed>,
    /// The revision and handing over written or tried last, and what came
    /// of it; revision 0 is what was read at the start.
    written: watch::Receiver<(u64, u64, Written)>,
    last: Kept,
    rev: u64,
    /// Handings over so far.
    handed: u64,
}

impl Journal {
    /// The writer for `root`, holding `kept` (read from there): `told`
    /// hears what came of each copy it wrote, in order. `protecting`: what
    /// is there could not be read nor set aside, so nothing is written
    /// (each copy told as not) until a try to set it aside succeeds.
    #[must_use]
    pub fn spawn(
        root: PathBuf,
        kept: Kept,
        mut protecting: bool,
        told: impl Fn(u64, Written) + Send + 'static,
    ) -> Self {
        let (keep, mut to_keep) = watch::channel((0, 0, kept.clone()));
        let (wrote, written) = watch::channel((0, 0, Ok(())));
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
                let (rev, handed, kept) = to_keep.borrow_and_update().clone();
                let root = root.clone();
                let guarded = protecting;
                let (safe, result) = match tokio::task::spawn_blocking(move || {
                    if guarded && let Err(e) = kept::set_aside(&root) {
                        return (
                            false,
                            Err(format!(
                                "not written, so as not to write over what was kept before \
                                 and could not be read, which cannot be moved aside: {e}"
                            )),
                        );
                    }
                    (true, kept::write(&root, &kept))
                })
                .await
                {
                    Ok(done) => done,
                    Err(e) => (!guarded, Err(e.to_string())),
                };
                // Set aside once, it is safe: what is written next is ours.
                protecting &= !safe;
                failures = if result.is_ok() { 0 } else { failures + 1 };
                let _ = wrote.send_replace((rev, handed, result.clone()));
                told(rev, result);
            }
        });
        Self {
            keep,
            written,
            last: kept,
            rev: 0,
            handed: 0,
        }
    }

    /// Hands `kept` to the writer if it changed: the revision holding it.
    pub fn keep(&mut self, kept: Kept) -> u64 {
        if kept != self.last {
            self.rev += 1;
            self.handed += 1;
            self.last = kept.clone();
            let _ = self.keep.send((self.rev, self.handed, kept));
        }
        self.rev
    }

    /// Hands over `kept` and waits at most `within` for what came of it:
    /// written already, at once; otherwise written afresh, a revision that
    /// failed before included.
    ///
    /// # Errors
    /// It could not be written, or was not within `within`.
    pub async fn flush(&mut self, kept: Kept, within: Duration) -> Written {
        // Watched from before it is handed over: an answer however quick
        // is seen.
        let mut written = self.written.clone();
        written.mark_unchanged();
        let rev = self.keep(kept.clone());
        {
            let (at, _, result) = &*written.borrow();
            if *at == rev && result.is_ok() {
                return Ok(());
            }
        }
        self.handed += 1;
        let handed = self.handed;
        self.keep.send_replace((rev, handed, kept));
        let waited = tokio::time::timeout(within, async {
            loop {
                if written.changed().await.is_err() {
                    return Err("the desk's writer stopped".to_owned());
                }
                // An earlier try of the same revision is not this one's.
                let (at, which, result) = written.borrow_and_update().clone();
                if at >= rev && which >= handed {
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
        let mut journal = Journal::spawn(dir.path().to_owned(), Kept::default(), false, |_, _| {});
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
        let mut journal = Journal::spawn(
            dir.path().to_owned(),
            Kept::default(),
            false,
            move |rev, w| {
                let _ = said.send((rev, w.is_ok()));
            },
        );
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
        let mut journal = Journal::spawn(dir.path().to_owned(), Kept::default(), false, |_, _| {});
        let flushed = journal.flush(holding("lost"), Duration::from_secs(2)).await;
        assert!(flushed.is_err_and(|why| !why.contains("within")));
    }

    /// A copy written already is not written again; one written as soon as
    /// it is handed over is seen however quickly it is.
    #[tokio::test]
    async fn a_flush_sees_its_own_copy_and_only_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let (said, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let mut journal = Journal::spawn(
            dir.path().to_owned(),
            Kept::default(),
            false,
            move |rev, w| {
                let _ = said.send((rev, w.is_ok()));
            },
        );
        let rev = journal.keep(holding("once"));
        assert_eq!(heard.recv().await, Some((rev, true)));
        journal
            .flush(holding("once"), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(heard.try_recv().is_err(), "written again");
        for n in 0..20 {
            journal
                .flush(holding(&n.to_string()), Duration::from_secs(5))
                .await
                .unwrap();
            assert_eq!(kept::read(dir.path()), Ok(holding(&n.to_string())));
        }
    }

    /// A revision that failed is written afresh when flushed, and the
    /// earlier failure is not taken for the flush's answer.
    #[tokio::test]
    async fn a_flush_of_a_revision_that_failed_writes_it_again() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("desktop"), b"").unwrap();
        let (said, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let mut journal = Journal::spawn(
            dir.path().to_owned(),
            Kept::default(),
            false,
            move |rev, w| {
                let _ = said.send((rev, w.is_ok()));
            },
        );
        let rev = journal.keep(holding("late"));
        assert_eq!(heard.recv().await, Some((rev, false)));
        std::fs::remove_file(dir.path().join("desktop")).unwrap();
        journal
            .flush(holding("late"), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(kept::read(dir.path()), Ok(holding("late")));
    }

    /// What was kept and could be neither read nor set aside is never
    /// written over: each copy is told as not written, until it can be set
    /// aside; then copies are written again.
    #[tokio::test]
    async fn what_could_not_be_read_nor_set_aside_is_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        // A folder where the copy goes: unreadable, and no link moves it.
        std::fs::create_dir_all(kept::path(dir.path()).join("inside")).unwrap();
        let unread = kept::read(dir.path()).unwrap_err();
        assert!(unread.protecting, "{unread:?}");
        let mut journal = Journal::spawn(dir.path().to_owned(), Kept::default(), true, |_, _| {});
        let refused = journal.flush(holding("mine"), Duration::from_secs(5)).await;
        assert!(
            refused
                .as_ref()
                .is_err_and(|why| why.contains("so as not to write over")),
            "{refused:?}"
        );
        assert!(kept::path(dir.path()).join("inside").is_dir());
        // Gone, as the user moved it: copies are written again.
        std::fs::remove_dir_all(kept::path(dir.path())).unwrap();
        journal
            .flush(holding("mine"), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(kept::read(dir.path()), Ok(holding("mine")));
    }
}
