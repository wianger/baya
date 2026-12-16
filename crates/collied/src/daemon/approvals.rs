//! Which approvals the host's devices are shown (design §6): a pure record,
//! told what the sessions' logs say, answering with what the devices must
//! hear. It has two sources, and keeps them from undoing each other:
//!
//! - the live events of each session, as its worker persists them;
//! - a read of a session's whole log, started when its worker connects
//!   (approvals asked before this daemon ran are found only there).
//!
//! The read is slow and its picture ends where it was read. Whatever the
//! live events said after the read began is newer, whichever way: a
//! decision heard live is not brought back by the read, and a question heard
//! live is not withdrawn because the read did not see it.

use std::collections::{BTreeMap, BTreeSet};

use core_schema::control::PendingApproval;
use core_schema::ids::{RequestId, SessionId};

type Key = (SessionId, RequestId);

/// What the devices must hear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Told {
    /// A question to show.
    Ask(Box<PendingApproval>),
    /// A question to take down: decided, withdrawn, or its worker gone.
    Cancel {
        session: SessionId,
        request_id: RequestId,
    },
}

#[derive(Debug, Default)]
pub(super) struct Approvals {
    pending: BTreeMap<Key, PendingApproval>,
    /// Sessions whose log is being read.
    reading: BTreeSet<SessionId>,
    /// Heard live since a session's log read began, kept only while it
    /// runs: decided ones, and asked ones. The read's answer yields to both.
    decided_live: BTreeSet<Key>,
    asked_live: BTreeSet<Key>,
}

impl Approvals {
    /// Every question waiting, for a device that just connected.
    pub(super) fn all(&self) -> Vec<PendingApproval> {
        self.pending.values().cloned().collect()
    }

    /// How many questions `session` waits on.
    pub(super) fn waiting(&self, session: SessionId) -> usize {
        self.pending.keys().filter(|(s, _)| *s == session).count()
    }

    /// A question of a session's, heard live.
    pub(super) fn asked(&mut self, approval: PendingApproval) -> Option<Told> {
        let key = (approval.session, approval.request_id);
        if self.reading.contains(&approval.session) {
            self.asked_live.insert(key);
        }
        if self.pending.contains_key(&key) {
            return None;
        }
        self.pending.insert(key, approval.clone());
        Some(Told::Ask(Box::new(approval)))
    }

    /// A question decided or withdrawn, heard live.
    pub(super) fn decided(&mut self, session: SessionId, request_id: RequestId) -> Option<Told> {
        let key = (session, request_id);
        if self.reading.contains(&session) {
            self.decided_live.insert(key);
        }
        self.pending.remove(&key).map(|_| Told::Cancel {
            session,
            request_id,
        })
    }

    /// A read of `session`'s log begins: only what is heard from now on
    /// outranks it.
    pub(super) fn reading(&mut self, session: SessionId) {
        self.forget_heard(session);
        self.reading.insert(session);
    }

    /// What the read of `session`'s log found waiting.
    pub(super) fn found(
        &mut self,
        session: SessionId,
        approvals: Vec<PendingApproval>,
    ) -> Vec<Told> {
        let mut told = Vec::new();
        let gone: Vec<Key> = self
            .pending
            .keys()
            .filter(|key| {
                key.0 == session
                    && !self.asked_live.contains(key)
                    && !approvals.iter().any(|a| a.request_id == key.1)
            })
            .copied()
            .collect();
        for key in gone {
            self.pending.remove(&key);
            told.push(Told::Cancel {
                session: key.0,
                request_id: key.1,
            });
        }
        for approval in approvals {
            let key = (session, approval.request_id);
            if self.decided_live.contains(&key) || self.pending.contains_key(&key) {
                continue;
            }
            self.pending.insert(key, approval.clone());
            told.push(Told::Ask(Box::new(approval)));
        }
        self.forget_heard(session);
        told
    }

    /// `session`'s worker is gone: its questions can no longer be answered.
    pub(super) fn gone(&mut self, session: SessionId) -> Vec<Told> {
        self.forget_heard(session);
        let gone: Vec<Key> = self
            .pending
            .keys()
            .filter(|(s, _)| *s == session)
            .copied()
            .collect();
        gone.into_iter()
            .map(|key| {
                self.pending.remove(&key);
                Told::Cancel {
                    session: key.0,
                    request_id: key.1,
                }
            })
            .collect()
    }

    /// Ends what was kept for a read of `session`'s log.
    fn forget_heard(&mut self, session: SessionId) {
        self.reading.remove(&session);
        self.decided_live.retain(|(s, _)| *s != session);
        self.asked_live.retain(|(s, _)| *s != session);
    }
}

#[cfg(test)]
mod tests {
    use core_schema::event::ApprovalContext;
    use core_schema::ids::{DeviceId, FenceEpoch, UnixMillis};

    use super::*;

    const SESSION: SessionId = SessionId([7; 16]);

    fn approval(request: u8) -> PendingApproval {
        PendingApproval {
            host: DeviceId::new("desk").unwrap(),
            session: SESSION,
            request_id: RequestId([request; 16]),
            fence_epoch: FenceEpoch(1),
            context: ApprovalContext {
                tool_call: None,
                command: None,
                title: "May I?".to_owned(),
                summary: None,
                options: Vec::new(),
                expires_at: UnixMillis(0),
            },
        }
    }

    fn cancel(request: u8) -> Told {
        Told::Cancel {
            session: SESSION,
            request_id: RequestId([request; 16]),
        }
    }

    #[test]
    fn a_question_asked_while_the_log_is_read_stays() {
        let mut approvals = Approvals::default();
        approvals.reading(SESSION);
        assert_eq!(
            approvals.asked(approval(2)),
            Some(Told::Ask(Box::new(approval(2))))
        );
        // The read ended before 2 was written.
        assert_eq!(approvals.found(SESSION, vec![]), []);
        assert_eq!(approvals.all(), [approval(2)]);
    }

    #[test]
    fn a_question_decided_while_the_log_is_read_does_not_come_back() {
        let mut approvals = Approvals::default();
        approvals.reading(SESSION);
        assert_eq!(approvals.decided(SESSION, RequestId([1; 16])), None);
        assert_eq!(approvals.found(SESSION, vec![approval(1)]), []);
        assert_eq!(approvals.all(), []);
    }

    #[test]
    fn the_read_brings_older_questions_and_takes_down_what_is_over() {
        let mut approvals = Approvals::default();
        // Shown since an earlier read; decided while this daemon looked
        // away (the worker reconnected).
        assert!(approvals.asked(approval(1)).is_some());
        approvals.reading(SESSION);
        assert_eq!(
            approvals.found(SESSION, vec![approval(3)]),
            [cancel(1), Told::Ask(Box::new(approval(3)))]
        );
        assert_eq!(approvals.waiting(SESSION), 1);
        // What was heard before this read no longer outranks the next.
        approvals.reading(SESSION);
        assert_eq!(approvals.found(SESSION, vec![]), [cancel(3)]);
    }

    #[test]
    fn what_is_heard_is_kept_only_while_a_read_runs() {
        let mut approvals = Approvals::default();
        assert!(approvals.asked(approval(1)).is_some());
        assert!(approvals.decided(SESSION, RequestId([1; 16])).is_some());
        assert!(approvals.asked_live.is_empty() && approvals.decided_live.is_empty());
        approvals.reading(SESSION);
        assert!(approvals.asked(approval(2)).is_some());
        assert_eq!(approvals.asked_live.len(), 1);
        approvals.found(SESSION, Vec::new());
        assert!(approvals.asked_live.is_empty() && approvals.reading.is_empty());
    }

    #[test]
    fn a_gone_worker_takes_its_questions_down() {
        let mut approvals = Approvals::default();
        assert!(approvals.asked(approval(1)).is_some());
        assert_eq!(approvals.asked(approval(1)), None);
        assert_eq!(approvals.gone(SESSION), [cancel(1)]);
        assert_eq!(approvals.all(), []);
    }
}
