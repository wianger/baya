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

/// A new session's form as typed: never what was looked up of its folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Form {
    pub session: SessionId,
    pub agent: String,
    pub folder: String,
    pub worktree: bool,
    pub prompt: Draft,
}

/// A new session asked for and not known to have started: its form, what
/// was asked (the same IDs and first prompt, whenever asked again), and
/// why it failed, if it did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub form: Form,
    pub request: core_schema::control::NewSession,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub sessions: Vec<(SessionId, Typed)>,
    /// Text kept for sessions deleted since, until it is let go.
    pub orphans: Vec<(SessionId, Typed)>,
    pub layout: Option<Layout>,
    /// The new session's form open or put aside: it comes back next time.
    pub draft: Option<Form>,
    /// New sessions asked for, kept before each is asked: none is lost
    /// however the desk closes, each to be asked again as it was.
    pub starts: Vec<Start>,
}

/// Where the desk keeps it under the host's data directory `root`.
#[must_use]
pub fn path(root: &Path) -> PathBuf {
    root.join("desktop").join("kept")
}

/// Why what was kept could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub why: String,
    /// It is still where the desk writes: nothing may be written there
    /// until it is set aside ([`set_aside`]).
    pub protecting: bool,
}

/// What was kept under `root`: nothing, the first time.
///
/// # Errors
/// It cannot be read, or is not what this desk writes: then it is set
/// aside, beside it, so what the desk keeps next never writes over it;
/// if that fails too, it is still to be protected.
pub fn read(root: &Path) -> Result<Kept, Unread> {
    let path = path(root);
    let why = match std::fs::read(&path) {
        Ok(bytes) => match core_schema::codec::decode(&bytes) {
            Ok(kept) => return Ok(kept),
            Err(e) => format!("{}: not what the desk keeps ({e})", path.display()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Kept::default()),
        Err(e) => format!("{}: {e}", path.display()),
    };
    Err(match set_aside(root) {
        Ok(Some(aside)) => Unread {
            why: format!("{why}; moved to {}", aside.display()),
            protecting: false,
        },
        Ok(None) => Unread {
            why,
            protecting: false,
        },
        Err(moved) => Unread {
            why: format!(
                "{why}, and it cannot be moved aside ({moved}): nothing is kept until it can be"
            ),
            protecting: true,
        },
    })
}

/// Moves what is kept under `root` aside, beside it, under a name no file
/// has (`kept.<ms>.unread`, then `-2`, …): never over another. Where it
/// went; `None` when nothing was there.
///
/// # Errors
/// It could not be moved.
pub fn set_aside(root: &Path) -> Result<Option<PathBuf>, String> {
    let path = path(root);
    let dir = path.parent().unwrap_or(root);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    for n in 1..=100 {
        let name = if n == 1 {
            format!("kept.{ms}.unread")
        } else {
            format!("kept.{ms}-{n}.unread")
        };
        let aside = dir.join(name);
        // A link fails where the name is taken: no rename can write over
        // another file put there meanwhile.
        match std::fs::hard_link(&path, &aside) {
            Ok(()) => {
                return std::fs::remove_file(&path)
                    .map(|()| Some(aside))
                    .map_err(|e| format!("{}: {e}", path.display()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", aside.display())),
        }
    }
    Err(format!(
        "{}: every name to move it to is taken",
        dir.display()
    ))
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

    fn form(folder: &str) -> Form {
        Form {
            session: SessionId([5; 16]),
            agent: "echo".to_owned(),
            folder: folder.to_owned(),
            worktree: false,
            prompt: Draft {
                text: "go".to_owned(),
                mentions: Vec::new(),
            },
        }
    }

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
            draft: Some(form("/src/half")),
            starts: vec![Start {
                form: form("/src/app"),
                request: core_schema::control::NewSession {
                    session: SessionId([5; 16]),
                    agent: "echo".to_owned(),
                    place: core_schema::control::Place::Directory {
                        path: "/src/app".to_owned(),
                    },
                    mode: None,
                    prompt: core_schema::prompt::text("go"),
                    prompt_id: PromptId([5; 16]),
                    shell: None,
                },
                error: Some("not answered".to_owned()),
            }],
        };
        write(dir.path(), &kept).unwrap();
        assert_eq!(read(dir.path()), Ok(kept));
    }

    /// Each file that is not what the desk keeps is set aside under a name
    /// of its own: a second never writes over the first.
    #[test]
    fn what_cannot_be_read_is_set_aside_never_over_another() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(path(dir.path()).parent().unwrap()).unwrap();
        for bytes in [b"\xff\xff\xff".as_slice(), b"\xfe\xfe"] {
            std::fs::write(path(dir.path()), bytes).unwrap();
            let unread = read(dir.path()).unwrap_err();
            assert!(unread.why.contains("not what the desk keeps"), "{unread:?}");
            assert!(!unread.protecting);
            assert_eq!(read(dir.path()), Ok(Kept::default()));
        }
        let mut aside: Vec<Vec<u8>> = std::fs::read_dir(path(dir.path()).parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".unread"))
            .map(|e| std::fs::read(e.path()).unwrap())
            .collect();
        aside.sort();
        assert_eq!(aside, [b"\xfe\xfe".to_vec(), b"\xff\xff\xff".to_vec()]);
    }
}
