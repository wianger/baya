//! What a host keeps of a deleted session's companion shells: which the
//! delete said to stop, and what has come of them. Written before the
//! session is deleted, so a host that stops meanwhile knows, as it starts
//! again, what it was asked to do and how far it got.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::control::ShellCleanup;
use crate::ids::{SessionId, TermId, UnixMillis};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct KeptCleanup {
    pub session: SessionId,
    /// The tags of the shells to stop, as the user was shown them; the
    /// others are kept as the user's own.
    pub stop: Vec<String>,
    /// What has come of it so far, every try's together.
    pub done: ShellCleanup,
    /// A try has ended: before one, [`Self::done`] says nothing yet.
    pub tried: bool,
    pub asked_at: UnixMillis,
}

impl KeptCleanup {
    /// A cleanup asked for and not yet tried.
    #[must_use]
    pub fn asked(session: SessionId, stop: Vec<String>, asked_at: UnixMillis) -> Self {
        Self {
            session,
            stop,
            done: ShellCleanup::default(),
            tried: false,
            asked_at,
        }
    }

    /// Every shell seen to: nothing is left to try.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.tried && self.done.settled()
    }

    /// A try came to `this`: those stopped or kept add up across tries,
    /// what failed or went unseen is as this try left it.
    pub fn add(&mut self, this: ShellCleanup) {
        fn join(all: &mut Vec<TermId>, more: Vec<TermId>) {
            for term in more {
                if !all.contains(&term) {
                    all.push(term);
                }
            }
        }
        join(&mut self.done.stopped, this.stopped);
        join(&mut self.done.kept, this.kept);
        self.done.failed = this.failed;
        self.done.unseen = this.unseen;
        self.tried = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tries_add_up_and_the_last_says_what_is_left() {
        let mut kept = KeptCleanup::asked(SessionId([1; 16]), vec!["s1".to_owned()], UnixMillis(5));
        assert!(!kept.settled(), "not tried yet");
        kept.add(ShellCleanup {
            stopped: vec![TermId(1)],
            kept: Vec::new(),
            failed: vec![(TermId(2), "busy".to_owned())],
            unseen: None,
        });
        assert!(!kept.settled());
        kept.add(ShellCleanup {
            stopped: vec![TermId(2)],
            kept: vec![TermId(3)],
            failed: Vec::new(),
            unseen: None,
        });
        assert!(kept.settled());
        assert_eq!(kept.done.stopped, vec![TermId(1), TermId(2)]);
        assert_eq!(kept.done.kept, vec![TermId(3)]);
        kept.add(ShellCleanup {
            unseen: Some("hc is gone".to_owned()),
            ..ShellCleanup::default()
        });
        assert!(!kept.settled(), "an unseen try is not settled");
        assert_eq!(kept.done.stopped.len(), 2, "what was done stays done");
    }
}
