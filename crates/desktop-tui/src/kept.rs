//! What the desk keeps between runs, beside the host's data: the text typed
//! for each session and not yet sent, what was being sent when it closed,
//! and how its tabs and panes were laid out. Written whole each time it changes, by replacing the file, so a
//! crash leaves the last whole copy; nothing in it decides anything on the
//! host.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use core_schema::ids::{PromptId, SessionId, TermId, TurnId};
use serde::{Deserialize, Serialize};

use crate::input::Draft;
use crate::panes::Panes;

/// What a submission was sent as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sent {
    /// A prompt, under the ID the worker takes once.
    Prompt(PromptId),
    /// Added to the running turn: the worker cannot tell it twice.
    Steer(TurnId),
}

/// A submission's own name, minted as Enter is pressed: every answer
/// about it names it, so none settles another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SubmitId(pub [u8; 16]);

impl SubmitId {
    /// A new one.
    ///
    /// # Errors
    /// The system has no randomness to give.
    pub fn new() -> Result<Self, String> {
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|e| format!("no ID could be made for it ({e})"))?;
        Ok(Self(id))
    }
}

/// Text sent to a session, kept from before it went until it is known to
/// have arrived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub id: SubmitId,
    pub sent: Sent,
    pub draft: Draft,
}

/// One session's kept text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Typed {
    /// What its editor holds.
    pub draft: Draft,
    /// What was sent and not known to have arrived, oldest first.
    pub sending: Vec<Submission>,
}

/// How the desk was laid out: restored, it only arranges; a pane whose
/// session or terminal is gone says so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub panes: Panes,
    pub sidebar: bool,
    /// Folders folded away, by key.
    pub collapsed: Vec<String>,
    /// The start each terminal pane showed (when it was made), so a
    /// number given since to another terminal is never taken for it.
    pub shells: Vec<(TermId, u64)>,
    /// The desk takes the mouse.
    pub mouse: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub sessions: Vec<(SessionId, Typed)>,
    /// Text kept for sessions deleted since, until it is let go.
    pub orphans: Vec<(SessionId, Typed)>,
    pub layout: Option<Layout>,
}

/// Where the desk keeps it under the host's data directory `root`.
#[must_use]
pub fn path(root: &Path) -> PathBuf {
    root.join("desktop").join("kept")
}

/// What was kept under `root`: nothing, the first time.
///
/// # Errors
/// It cannot be read, or is not what this desk writes: then it is moved
/// aside, beside it, so what the desk keeps next never writes over it.
pub fn read(root: &Path) -> Result<Kept, String> {
    let path = path(root);
    match std::fs::read(&path) {
        Ok(bytes) => core_schema::codec::decode(&bytes).map_err(|e| {
            let aside = path.with_extension("unread");
            match std::fs::rename(&path, &aside) {
                Ok(()) => format!(
                    "{}: not what the desk keeps ({e}); moved to {}",
                    path.display(),
                    aside.display()
                ),
                Err(moved) => format!(
                    "{}: not what the desk keeps ({e}), and it cannot be moved aside: {moved}",
                    path.display()
                ),
            }
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Kept::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Keeps `kept` under `root`, replacing what was kept.
///
/// # Errors
/// It cannot be written.
pub fn write(root: &Path, kept: &Kept) -> Result<(), String> {
    let path = path(root);
    let dir = path.parent().unwrap_or(root);
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    std::fs::create_dir_all(dir).map_err(failed)?;
    let draft = dir.join(format!("kept.{}.new", std::process::id()));
    let written = std::fs::File::create(&draft).and_then(|mut file| {
        file.write_all(&core_schema::codec::encode(kept))?;
        file.sync_all()
    });
    if let Err(e) = written.and_then(|()| std::fs::rename(&draft, &path)) {
        let _ = std::fs::remove_file(&draft);
        return Err(failed(e));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_is_read_back_and_a_root_with_none_has_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), Ok(Kept::default()));
        let kept = Kept {
            sessions: vec![(
                SessionId([1; 16]),
                Typed {
                    draft: Draft {
                        text: "half a thought".to_owned(),
                        mentions: Vec::new(),
                    },
                    sending: vec![Submission {
                        id: SubmitId([3; 16]),
                        sent: Sent::Prompt(PromptId([7; 16])),
                        draft: Draft {
                            text: "sent?".to_owned(),
                            mentions: Vec::new(),
                        },
                    }],
                },
            )],
            orphans: vec![(
                SessionId([2; 16]),
                Typed {
                    draft: Draft {
                        text: "left behind".to_owned(),
                        mentions: Vec::new(),
                    },
                    sending: Vec::new(),
                },
            )],
            layout: Some(Layout {
                panes: Panes::default(),
                sidebar: false,
                collapsed: vec!["/src/collie".to_owned()],
                shells: vec![
                    (TermId(3), 1_700_000_000_003),
                    (TermId(4), 1_700_000_000_004),
                ],
                mouse: false,
            }),
        };
        write(dir.path(), &kept).unwrap();
        assert_eq!(read(dir.path()), Ok(kept));
        std::fs::write(path(dir.path()), b"\xff\xff\xff").unwrap();
        assert!(
            read(dir.path())
                .unwrap_err()
                .contains("not what the desk keeps")
        );
        // Kept aside, never written over.
        assert_eq!(
            std::fs::read(path(dir.path()).with_extension("unread")).unwrap(),
            b"\xff\xff\xff"
        );
        assert_eq!(read(dir.path()), Ok(Kept::default()));
    }
}
