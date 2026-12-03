//! The host's coordination arbiter (design §6): one lock table, one wait
//! graph and the message topics, for every session on the host. A wait that
//! would close a cycle in the graph is refused at once.
//!
//! Pure: callers feed it requests and deliver the answers it returns, which
//! may be for other sessions (a release grants a waiter; a notify wakes
//! listeners).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use core_schema::ids::SessionId;
use core_schema::worker::{CoordOutcome, CoordRequest};

/// A request waiting for its answer: the worker's ID for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ticket {
    pub session: SessionId,
    pub id: u32,
}

/// An answer to deliver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub to: Ticket,
    pub outcome: CoordOutcome,
}

#[derive(Debug, Default)]
pub struct Arbiter {
    holders: BTreeMap<String, SessionId>,
    /// Waiters per resource, first come first served.
    queues: BTreeMap<String, VecDeque<Ticket>>,
    listeners: BTreeMap<String, Vec<Ticket>>,
}

impl Arbiter {
    #[must_use]
    pub fn holder(&self, resource: &str) -> Option<SessionId> {
        self.holders.get(resource).copied()
    }

    /// Handles `request` from `from`; the answers to deliver, possibly none
    /// yet (a wait).
    pub fn request(&mut self, from: Ticket, request: CoordRequest) -> Vec<Answer> {
        let now = |outcome| vec![Answer { to: from, outcome }];
        match request {
            CoordRequest::Claim { resource } => match self.holders.get(&resource) {
                Some(&holder) if holder != from.session => now(CoordOutcome::Busy { holder }),
                _ => {
                    self.holders.insert(resource, from.session);
                    now(CoordOutcome::Held)
                }
            },
            CoordRequest::Release { resource } => {
                if self.holders.get(&resource) != Some(&from.session) {
                    return now(CoordOutcome::Refused(format!(
                        "this session does not hold {resource}"
                    )));
                }
                self.holders.remove(&resource);
                let mut answers = now(CoordOutcome::Released);
                answers.extend(self.grant(&resource));
                answers
            }
            CoordRequest::Wait { resource } => match self.holders.get(&resource) {
                None => {
                    self.holders.insert(resource, from.session);
                    now(CoordOutcome::Held)
                }
                Some(&holder) if holder == from.session => now(CoordOutcome::Held),
                Some(&holder) => {
                    if let Some(path) = self.path(holder, from.session) {
                        let mut cycle = vec![from.session];
                        cycle.extend(path);
                        return now(CoordOutcome::Deadlock { cycle });
                    }
                    self.queues.entry(resource).or_default().push_back(from);
                    Vec::new()
                }
            },
            CoordRequest::Listen { topic } => {
                self.listeners.entry(topic).or_default().push(from);
                Vec::new()
            }
            CoordRequest::Notify { topic, message } => {
                let woken = self.listeners.remove(&topic).unwrap_or_default();
                let delivered = u32::try_from(woken.len()).unwrap_or(u32::MAX);
                let mut answers: Vec<Answer> = woken
                    .into_iter()
                    .map(|to| Answer {
                        to,
                        outcome: CoordOutcome::Message {
                            from: from.session,
                            message: message.clone(),
                        },
                    })
                    .collect();
                answers.push(Answer {
                    to: from,
                    outcome: CoordOutcome::Notified { delivered },
                });
                answers
            }
        }
    }

    /// A worker told a new arbiter what its session holds.
    pub fn holding(&mut self, session: SessionId, resources: Vec<String>) {
        for resource in resources {
            // Holders were exclusive before the arbiter restarted; the first
            // to report a resource keeps it.
            self.holders.entry(resource).or_insert(session);
        }
    }

    /// The session's worker is gone: what it held is free, what it waited
    /// for is forgotten.
    pub fn gone(&mut self, session: SessionId) -> Vec<Answer> {
        for waiters in self.queues.values_mut() {
            waiters.retain(|t| t.session != session);
        }
        self.queues.retain(|_, waiters| !waiters.is_empty());
        for listeners in self.listeners.values_mut() {
            listeners.retain(|t| t.session != session);
        }
        self.listeners.retain(|_, listeners| !listeners.is_empty());
        let freed: Vec<String> = self
            .holders
            .iter()
            .filter(|(_, holder)| **holder == session)
            .map(|(resource, _)| resource.clone())
            .collect();
        let mut answers = Vec::new();
        for resource in freed {
            self.holders.remove(&resource);
            answers.extend(self.grant(&resource));
        }
        answers
    }

    /// Gives a free resource to its first waiter.
    fn grant(&mut self, resource: &str) -> Vec<Answer> {
        let Some(waiters) = self.queues.get_mut(resource) else {
            return Vec::new();
        };
        let next = waiters.pop_front();
        if waiters.is_empty() {
            self.queues.remove(resource);
        }
        next.map(|to| {
            self.holders.insert(resource.to_owned(), to.session);
            Answer {
                to,
                outcome: CoordOutcome::Held,
            }
        })
        .into_iter()
        .collect()
    }

    /// Sessions `from` waits for, directly: holders of what it waits on.
    fn waits_for(&self, from: SessionId) -> BTreeSet<SessionId> {
        self.queues
            .iter()
            .filter(|(_, waiters)| waiters.iter().any(|t| t.session == from))
            .filter_map(|(resource, _)| self.holders.get(resource).copied())
            .collect()
    }

    /// A chain of waits from `from` to `to`, `from` first, if there is one.
    fn path(&self, from: SessionId, to: SessionId) -> Option<Vec<SessionId>> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![vec![from]];
        while let Some(path) = stack.pop() {
            let last = *path.last().expect("paths are never empty");
            if last == to {
                return Some(path);
            }
            if !seen.insert(last) {
                continue;
            }
            for next in self.waits_for(last) {
                let mut longer = path.clone();
                longer.push(next);
                stack.push(longer);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: SessionId = SessionId([0xa; 16]);
    const B: SessionId = SessionId([0xb; 16]);
    const C: SessionId = SessionId([0xc; 16]);

    fn t(session: SessionId, id: u32) -> Ticket {
        Ticket { session, id }
    }

    fn claim(r: &str) -> CoordRequest {
        CoordRequest::Claim {
            resource: r.to_owned(),
        }
    }

    fn wait(r: &str) -> CoordRequest {
        CoordRequest::Wait {
            resource: r.to_owned(),
        }
    }

    fn release(r: &str) -> CoordRequest {
        CoordRequest::Release {
            resource: r.to_owned(),
        }
    }

    fn answer(to: Ticket, outcome: CoordOutcome) -> Answer {
        Answer { to, outcome }
    }

    #[test]
    fn claims_are_exclusive_and_reentrant() {
        let mut arb = Arbiter::default();
        assert_eq!(
            arb.request(t(A, 1), claim("x")),
            vec![answer(t(A, 1), CoordOutcome::Held)]
        );
        assert_eq!(
            arb.request(t(A, 2), claim("x")),
            vec![answer(t(A, 2), CoordOutcome::Held)]
        );
        assert_eq!(
            arb.request(t(B, 1), claim("x")),
            vec![answer(t(B, 1), CoordOutcome::Busy { holder: A })]
        );
        assert!(matches!(
            arb.request(t(B, 2), release("x"))[0].outcome,
            CoordOutcome::Refused(_)
        ));
    }

    #[test]
    fn a_release_grants_the_first_waiter() {
        let mut arb = Arbiter::default();
        arb.request(t(A, 1), claim("x"));
        assert_eq!(arb.request(t(B, 1), wait("x")), Vec::new());
        assert_eq!(arb.request(t(C, 1), wait("x")), Vec::new());
        assert_eq!(
            arb.request(t(A, 2), release("x")),
            vec![
                answer(t(A, 2), CoordOutcome::Released),
                answer(t(B, 1), CoordOutcome::Held)
            ]
        );
        assert_eq!(arb.holder("x"), Some(B));
        // B's worker dies: C is next.
        assert_eq!(arb.gone(B), vec![answer(t(C, 1), CoordOutcome::Held)]);
        assert_eq!(arb.holder("x"), Some(C));
    }

    #[test]
    fn a_wait_that_closes_a_cycle_is_refused() {
        let mut arb = Arbiter::default();
        arb.request(t(A, 1), claim("x"));
        arb.request(t(B, 1), claim("y"));
        arb.request(t(C, 1), claim("z"));
        assert_eq!(arb.request(t(A, 2), wait("y")), Vec::new());
        assert_eq!(arb.request(t(B, 2), wait("z")), Vec::new());
        assert_eq!(
            arb.request(t(C, 2), wait("x")),
            vec![answer(
                t(C, 2),
                CoordOutcome::Deadlock {
                    cycle: vec![C, A, B, C]
                }
            )]
        );
        // Nothing changed: B still gets z when C lets go.
        assert_eq!(
            arb.request(t(C, 3), release("z")),
            vec![
                answer(t(C, 3), CoordOutcome::Released),
                answer(t(B, 2), CoordOutcome::Held)
            ]
        );
    }

    #[test]
    fn notify_wakes_every_listener_once() {
        let mut arb = Arbiter::default();
        let listen = CoordRequest::Listen {
            topic: "build".to_owned(),
        };
        assert_eq!(arb.request(t(A, 1), listen.clone()), Vec::new());
        assert_eq!(arb.request(t(B, 1), listen), Vec::new());
        let notify = CoordRequest::Notify {
            topic: "build".to_owned(),
            message: "green".to_owned(),
        };
        let message = CoordOutcome::Message {
            from: C,
            message: "green".to_owned(),
        };
        assert_eq!(
            arb.request(t(C, 1), notify.clone()),
            vec![
                answer(t(A, 1), message.clone()),
                answer(t(B, 1), message),
                answer(t(C, 1), CoordOutcome::Notified { delivered: 2 }),
            ]
        );
        assert_eq!(
            arb.request(t(C, 2), notify),
            vec![answer(t(C, 2), CoordOutcome::Notified { delivered: 0 })]
        );
    }

    #[test]
    fn holdings_are_learned_again_after_a_restart() {
        let mut arb = Arbiter::default();
        arb.holding(A, vec!["x".to_owned()]);
        arb.holding(B, vec!["x".to_owned(), "y".to_owned()]);
        assert_eq!(arb.holder("x"), Some(A));
        assert_eq!(arb.holder("y"), Some(B));
    }
}
