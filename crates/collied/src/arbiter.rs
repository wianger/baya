//! The host's coordination arbiter (design §6): one lock table, one wait
//! graph and the message topics, for every session on the host.
//!
//! The wait graph has two kinds of edge: a `wait` for a resource points at
//! its holder, a `session_wait` at its target. A wait that would close a
//! cycle is refused at once, and so is a claim whose holder already waits,
//! through the graph, for the claimant: retrying could never succeed. A
//! resource handed to its next waiter moves the edges of the waiters
//! behind it to the new holder; one that closes a cycle so is ended then.
//! A session waits for a resource once: a second wait of its own would
//! queue behind the first and could never be granted while it holds it.
//!
//! A `session_wait` may point at a session on another host. This host
//! knows where such a session's own waits lead only by asking its host:
//! [`Arbiter::chase`] reports the paths that leave the host, for the
//! daemon to follow with probes (design §6, edge chasing) before it makes
//! the request. The arbiter's own checks stop at those edges.
//!
//! Pure: callers feed it requests and deliver the answers it returns, which
//! may be for other sessions (a release grants a waiter; a notify wakes
//! listeners). Every change to who holds what is also recorded, to be
//! persisted before the answers go out ([`Arbiter::take_changes`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use core_schema::collab::SessionRef;
use core_schema::ids::{DeviceId, SessionId};
use core_schema::worker::{CoordOutcome, ResourceRequest};

/// A request waiting for its answer: the worker's ID for it, and which
/// of the session's workers asked (its connection: IDs start again with
/// each), so that nothing meant for one reaches the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ticket {
    pub session: SessionId,
    pub worker: u64,
    pub id: u32,
}

/// An answer to deliver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub to: Ticket,
    pub outcome: CoordOutcome,
}

/// Where the waits from a session lead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chase {
    /// Back to the origin: the sessions on the way, the start first and the
    /// origin last.
    Cycle(Vec<SessionRef>),
    /// Not here; these paths (the start first) end at sessions of other
    /// hosts, whose waits only their hosts know.
    Open(Vec<Vec<SessionRef>>),
}

/// Which waits a chase follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waits {
    /// Made and still being admitted: what a new wait's own probes see, so
    /// two waits closing one cycle at once cannot both miss it.
    All,
    /// Made only: what a wait probed again in the background sees. A wait
    /// being admitted is its own probes' to settle.
    Made,
}

/// A wait of a session of this host: what to end when it is the one a
/// deadlock found later has to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// A queued resource wait.
    Resource(Ticket),
    /// A `session_wait`, here or forwarded.
    Session(Ticket),
}

/// A change to the lock table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Granted { resource: String, to: SessionId },
    Freed { resource: String },
}

/// Cloned to keep its state from before a request, put back if what the
/// request changed cannot be recorded.
#[derive(Clone, Debug)]
pub struct Arbiter {
    host: DeviceId,
    holders: BTreeMap<String, SessionId>,
    /// Waiters per resource, first come first served.
    queues: BTreeMap<String, VecDeque<Ticket>>,
    listeners: BTreeMap<String, Vec<Ticket>>,
    /// `session_wait`s: who waits for which session, here or elsewhere.
    session_waits: BTreeMap<Ticket, SessionRef>,
    /// Waits being admitted, while their probes run: who would wait for
    /// whom.
    proposed: BTreeMap<Ticket, SessionRef>,
    changes: Vec<Change>,
}

impl Arbiter {
    #[must_use]
    pub fn new(host: DeviceId) -> Self {
        Self {
            host,
            holders: BTreeMap::new(),
            queues: BTreeMap::new(),
            listeners: BTreeMap::new(),
            session_waits: BTreeMap::new(),
            proposed: BTreeMap::new(),
            changes: Vec::new(),
        }
    }

    #[must_use]
    pub fn holder(&self, resource: &str) -> Option<SessionId> {
        self.holders.get(resource).copied()
    }

    /// What `session` holds.
    #[must_use]
    pub fn held_by(&self, session: SessionId) -> Vec<String> {
        self.holders
            .iter()
            .filter(|(_, holder)| **holder == session)
            .map(|(resource, _)| resource.clone())
            .collect()
    }

    /// The lock table's changes since the last call, in order.
    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    /// Handles `request` from `from`; the answers to deliver, possibly none
    /// yet (a wait).
    pub fn request(&mut self, from: Ticket, request: ResourceRequest) -> Vec<Answer> {
        let now = |outcome| vec![Answer { to: from, outcome }];
        match request {
            ResourceRequest::Claim { resource } => match self.holders.get(&resource) {
                Some(&holder) if holder != from.session => {
                    now(match self.cycle(self.me(holder), from.session) {
                        Some(path) => self.deadlock(from.session, path),
                        None => CoordOutcome::Busy { holder },
                    })
                }
                _ => {
                    self.hold(resource, from.session);
                    now(CoordOutcome::Held)
                }
            },
            ResourceRequest::Release { resource } => {
                if self.holders.get(&resource) != Some(&from.session) {
                    return now(CoordOutcome::Refused(format!(
                        "this session does not hold {resource}"
                    )));
                }
                let mut answers = now(CoordOutcome::Released);
                answers.extend(self.free(&resource));
                answers
            }
            ResourceRequest::Wait { resource, .. } => match self.holders.get(&resource) {
                None => {
                    self.hold(resource, from.session);
                    now(CoordOutcome::Held)
                }
                Some(&holder) if holder == from.session => now(CoordOutcome::Held),
                Some(_)
                    if self
                        .queues
                        .get(&resource)
                        .is_some_and(|q| q.iter().any(|t| t.session == from.session)) =>
                {
                    now(CoordOutcome::Refused(format!(
                        "this session already waits for {resource}"
                    )))
                }
                Some(&holder) => {
                    if let Some(path) = self.cycle(self.me(holder), from.session) {
                        return now(self.deadlock(from.session, path));
                    }
                    self.queues.entry(resource).or_default().push_back(from);
                    Vec::new()
                }
            },
            ResourceRequest::Listen { topic, .. } => {
                self.listeners.entry(topic).or_default().push(from);
                Vec::new()
            }
            ResourceRequest::Notify { topic, message } => {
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

    /// Adds the edge of a `session_wait` from `from` to `target`, or the
    /// cycle it would close.
    ///
    /// # Errors
    /// The `Deadlock` outcome to answer with; nothing was added.
    pub fn wait_for_session(
        &mut self,
        from: Ticket,
        target: SessionRef,
    ) -> Result<(), CoordOutcome> {
        if let Some(path) = self.cycle(target, from.session) {
            return Err(self.deadlock(from.session, path));
        }
        self.session_waits.insert(from, target);
        Ok(())
    }

    /// Ends the resource wait or listen behind `ticket`, if it still
    /// waits: true if it did, and the caller answers it. What the session
    /// holds is untouched.
    pub fn withdraw(&mut self, ticket: Ticket) -> bool {
        let mut found = false;
        for waiters in self.queues.values_mut() {
            let before = waiters.len();
            waiters.retain(|t| *t != ticket);
            found |= waiters.len() != before;
        }
        self.queues.retain(|_, waiters| !waiters.is_empty());
        for listeners in self.listeners.values_mut() {
            let before = listeners.len();
            listeners.retain(|t| *t != ticket);
            found |= listeners.len() != before;
        }
        self.listeners.retain(|_, listeners| !listeners.is_empty());
        found
    }

    /// `ticket` asks to wait for `target`, and its probes go out: until
    /// [`Self::settled`], other new waits' chases see it.
    pub fn propose(&mut self, ticket: Ticket, target: SessionRef) {
        self.proposed.insert(ticket, target);
    }

    /// The probes of `ticket`'s proposed wait came back, or it was
    /// withdrawn: whether it was still proposed.
    pub fn settled(&mut self, ticket: Ticket) -> bool {
        self.proposed.remove(&ticket).is_some()
    }

    /// Every wait made by a session of this host, with the session it waits
    /// for: what the background probes go over.
    #[must_use]
    pub fn made(&self) -> Vec<(Ticket, SessionRef)> {
        let queued = self.queues.iter().filter_map(|(resource, waiters)| {
            let holder = self.me(*self.holders.get(resource)?);
            Some(waiters.iter().map(move |t| (*t, holder)))
        });
        queued
            .flatten()
            .chain(self.session_waits.iter().map(|(t, target)| (*t, *target)))
            .collect()
    }

    /// The waits of `session` that point at `next`, in ticket order.
    #[must_use]
    pub fn edges_toward(&self, session: SessionId, next: SessionRef) -> Vec<Edge> {
        let mut edges: Vec<Edge> = self
            .queues
            .iter()
            .filter(|(resource, _)| self.holders.get(*resource).map(|h| self.me(*h)) == Some(next))
            .flat_map(|(_, waiters)| waiters.iter().filter(|t| t.session == session))
            .map(|t| Edge::Resource(*t))
            .chain(
                self.session_waits
                    .iter()
                    .filter(|(t, target)| t.session == session && **target == next)
                    .map(|(t, _)| Edge::Session(*t)),
            )
            .collect();
        edges.sort_by_key(|e| match e {
            Edge::Resource(t) | Edge::Session(t) => *t,
        });
        edges
    }

    /// The `session_wait` behind `ticket` is over.
    pub fn session_waited(&mut self, ticket: Ticket) {
        self.session_waits.remove(&ticket);
    }

    /// A worker's account of what its session holds, authoritative: what
    /// it no longer names is freed (and granted to waiters), what it names
    /// is its own unless another session already holds it.
    pub fn holding(&mut self, session: SessionId, resources: Vec<String>) -> Vec<Answer> {
        let named: BTreeSet<String> = resources.into_iter().collect();
        let mut answers = Vec::new();
        for resource in self.held_by(session) {
            if !named.contains(&resource) {
                answers.extend(self.free(&resource));
            }
        }
        for resource in named {
            if !self.holders.contains_key(&resource) {
                self.hold(resource, session);
            }
        }
        answers
    }

    /// The session's worker is gone: what it held is free, what it waited
    /// for is forgotten. Waits on the session itself are the caller's to
    /// answer.
    pub fn gone(&mut self, session: SessionId) -> Vec<Answer> {
        for waiters in self.queues.values_mut() {
            waiters.retain(|t| t.session != session);
        }
        self.queues.retain(|_, waiters| !waiters.is_empty());
        for listeners in self.listeners.values_mut() {
            listeners.retain(|t| t.session != session);
        }
        self.listeners.retain(|_, listeners| !listeners.is_empty());
        self.session_waits.retain(|t, _| t.session != session);
        self.proposed.retain(|t, _| t.session != session);
        let mut answers = Vec::new();
        for resource in self.held_by(session) {
            answers.extend(self.free(&resource));
        }
        answers
    }

    /// The session is unresponsive: it keeps what it holds, frozen, but its
    /// own waits are dropped with its connection.
    pub fn frozen(&mut self, session: SessionId) {
        for waiters in self.queues.values_mut() {
            waiters.retain(|t| t.session != session);
        }
        self.queues.retain(|_, waiters| !waiters.is_empty());
        for listeners in self.listeners.values_mut() {
            listeners.retain(|t| t.session != session);
        }
        self.listeners.retain(|_, listeners| !listeners.is_empty());
        self.session_waits.retain(|t, _| t.session != session);
        self.proposed.retain(|t, _| t.session != session);
    }

    fn hold(&mut self, resource: String, to: SessionId) {
        self.holders.insert(resource.clone(), to);
        self.changes.push(Change::Granted { resource, to });
    }

    /// Frees a resource and gives it to its first waiter. The waiters
    /// behind it now wait for the new holder: one whose wait closes a
    /// cycle so is ended with the deadlock.
    fn free(&mut self, resource: &str) -> Vec<Answer> {
        self.holders.remove(resource);
        self.changes.push(Change::Freed {
            resource: resource.to_owned(),
        });
        let Some(next) = self.queues.get_mut(resource).and_then(VecDeque::pop_front) else {
            return Vec::new();
        };
        self.hold(resource.to_owned(), next.session);
        let mut answers = vec![Answer {
            to: next,
            outcome: CoordOutcome::Held,
        }];
        let behind: Vec<Ticket> = self
            .queues
            .get(resource)
            .map_or_else(Vec::new, |q| q.iter().copied().collect());
        for waiter in behind {
            if let Some(path) = self.cycle(self.me(next.session), waiter.session) {
                if let Some(queue) = self.queues.get_mut(resource) {
                    queue.retain(|t| *t != waiter);
                }
                answers.push(Answer {
                    to: waiter,
                    outcome: self.deadlock(waiter.session, path),
                });
            }
        }
        if self.queues.get(resource).is_some_and(VecDeque::is_empty) {
            self.queues.remove(resource);
        }
        answers
    }

    fn me(&self, session: SessionId) -> SessionRef {
        SessionRef {
            host: self.host,
            session,
        }
    }

    fn deadlock(&self, from: SessionId, path: Vec<SessionRef>) -> CoordOutcome {
        let cycle = std::iter::once(self.me(from)).chain(path).collect();
        CoordOutcome::Deadlock { cycle }
    }

    /// The sessions a session of this host waits for, directly: holders of
    /// what it waits on and the sessions it waits for, and with
    /// [`Waits::All`] those it is about to.
    fn waits_for(&self, from: SessionId, waits: Waits) -> BTreeSet<SessionRef> {
        let holders = self
            .queues
            .iter()
            .filter(|(_, waiters)| waiters.iter().any(|t| t.session == from))
            .filter_map(|(resource, _)| self.holders.get(resource).map(|h| self.me(*h)));
        let targets = self
            .session_waits
            .iter()
            .filter(|(t, _)| t.session == from)
            .map(|(_, target)| *target);
        let proposed = self
            .proposed
            .iter()
            .filter(|(t, _)| waits == Waits::All && t.session == from)
            .map(|(_, target)| *target);
        holders.chain(targets).chain(proposed).collect()
    }

    /// A chain of this host's waits from `start` back to `origin`.
    fn cycle(&self, start: SessionRef, origin: SessionId) -> Option<Vec<SessionRef>> {
        match self.chase(start, self.me(origin), &[], Waits::All) {
            Chase::Cycle(path) => Some(path),
            Chase::Open(_) => None,
        }
    }

    /// Follows `waits` from `start`, looking for `origin`, never through a
    /// session of `avoid` (where a probe has been already). A cycle found
    /// here wins over paths that leave the host.
    #[must_use]
    pub fn chase(
        &self,
        start: SessionRef,
        origin: SessionRef,
        avoid: &[SessionRef],
        waits: Waits,
    ) -> Chase {
        let mut seen: BTreeSet<SessionRef> = avoid.iter().copied().collect();
        let mut open = Vec::new();
        let mut stack = vec![vec![start]];
        while let Some(path) = stack.pop() {
            let Some(&last) = path.last() else { continue };
            if last == origin {
                return Chase::Cycle(path);
            }
            if !seen.insert(last) {
                continue;
            }
            if last.host != self.host {
                open.push(path);
                continue;
            }
            for next in self.waits_for(last.session, waits) {
                let mut longer = path.clone();
                longer.push(next);
                stack.push(longer);
            }
        }
        Chase::Open(open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: DeviceId = DeviceId::from_static("d15");
    const A: SessionId = SessionId([0xa; 16]);
    const B: SessionId = SessionId([0xb; 16]);
    const C: SessionId = SessionId([0xc; 16]);

    fn t(session: SessionId, id: u32) -> Ticket {
        Ticket {
            session,
            worker: 0,
            id,
        }
    }

    fn r(session: SessionId) -> SessionRef {
        SessionRef {
            host: HOST,
            session,
        }
    }

    fn claim(r: &str) -> ResourceRequest {
        ResourceRequest::Claim {
            resource: r.to_owned(),
        }
    }

    fn wait(r: &str) -> ResourceRequest {
        ResourceRequest::Wait {
            resource: r.to_owned(),
            limit: None,
        }
    }

    fn release(r: &str) -> ResourceRequest {
        ResourceRequest::Release {
            resource: r.to_owned(),
        }
    }

    fn answer(to: Ticket, outcome: CoordOutcome) -> Answer {
        Answer { to, outcome }
    }

    #[test]
    fn claims_are_exclusive_and_reentrant() {
        let mut arb = Arbiter::new(HOST);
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
        let mut arb = Arbiter::new(HOST);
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
    fn a_withdrawn_wait_leaves_the_queue_and_the_holder_alone() {
        let mut arb = Arbiter::new(HOST);
        arb.request(t(A, 1), claim("x"));
        arb.request(t(B, 1), wait("x"));
        arb.request(t(C, 1), wait("x"));
        let listen = ResourceRequest::Listen {
            topic: "t".to_owned(),
            limit: None,
        };
        assert_eq!(arb.request(t(C, 2), listen), Vec::new());
        assert!(arb.withdraw(t(B, 1)));
        assert!(!arb.withdraw(t(B, 1)), "only once");
        assert!(arb.withdraw(t(C, 2)));
        assert_eq!(arb.holder("x"), Some(A));
        assert_eq!(
            arb.request(t(A, 2), release("x")),
            vec![
                answer(t(A, 2), CoordOutcome::Released),
                answer(t(C, 1), CoordOutcome::Held)
            ]
        );
    }

    #[test]
    fn a_wait_that_closes_a_cycle_is_refused() {
        let mut arb = Arbiter::new(HOST);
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
                    cycle: vec![r(C), r(A), r(B), r(C)]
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
    fn a_session_waits_for_a_resource_once() {
        let mut arb = Arbiter::new(HOST);
        arb.request(t(A, 1), claim("r"));
        assert_eq!(arb.request(t(B, 1), wait("r")), Vec::new());
        assert!(matches!(
            &arb.request(t(B, 2), wait("r"))[0],
            Answer { to, outcome: CoordOutcome::Refused(why) }
                if *to == t(B, 2) && why.contains("already waits")
        ));
        assert_eq!(
            arb.request(t(A, 2), release("r")),
            vec![
                answer(t(A, 2), CoordOutcome::Released),
                answer(t(B, 1), CoordOutcome::Held)
            ]
        );
    }

    #[test]
    fn a_hand_over_that_closes_a_cycle_ends_the_wait_that_closed_it() {
        let mut arb = Arbiter::new(HOST);
        arb.request(t(A, 1), claim("r"));
        arb.request(t(C, 1), claim("s"));
        // B waits for r (held by A) and s (held by C); C waits for r.
        assert_eq!(arb.request(t(B, 1), wait("r")), Vec::new());
        assert_eq!(arb.request(t(B, 2), wait("s")), Vec::new());
        assert_eq!(arb.request(t(C, 2), wait("r")), Vec::new());
        // A lets r go to B: C now waits for B, which waits for C.
        assert_eq!(
            arb.request(t(A, 2), release("r")),
            vec![
                answer(t(A, 2), CoordOutcome::Released),
                answer(t(B, 1), CoordOutcome::Held),
                answer(
                    t(C, 2),
                    CoordOutcome::Deadlock {
                        cycle: vec![r(C), r(B), r(C)]
                    }
                ),
            ]
        );
        assert_eq!(arb.made(), vec![(t(B, 2), r(C))]);
    }

    #[test]
    fn notify_wakes_every_listener_once() {
        let mut arb = Arbiter::new(HOST);
        let listen = ResourceRequest::Listen {
            topic: "build".to_owned(),
            limit: None,
        };
        assert_eq!(arb.request(t(A, 1), listen.clone()), Vec::new());
        assert_eq!(arb.request(t(B, 1), listen), Vec::new());
        let notify = ResourceRequest::Notify {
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
    fn a_report_of_holdings_replaces_what_the_session_held() {
        let mut arb = Arbiter::new(HOST);
        assert_eq!(
            arb.holding(A, vec!["x".to_owned(), "y".to_owned()]),
            Vec::new()
        );
        // Another session cannot take what A reported first.
        arb.holding(B, vec!["x".to_owned(), "z".to_owned()]);
        assert_eq!(arb.holder("x"), Some(A));
        assert_eq!(arb.holder("z"), Some(B));
        assert_eq!(arb.request(t(C, 1), wait("y")), Vec::new());
        // A reconnects and no longer holds y: C gets it.
        assert_eq!(
            arb.holding(A, vec!["x".to_owned()]),
            vec![answer(t(C, 1), CoordOutcome::Held)]
        );
        assert_eq!(arb.holder("y"), Some(C));
    }

    #[test]
    fn every_change_to_the_table_is_recorded() {
        let mut arb = Arbiter::new(HOST);
        arb.request(t(A, 1), claim("x"));
        arb.request(t(B, 1), wait("x"));
        arb.request(t(A, 2), release("x"));
        let granted = |to| Change::Granted {
            resource: "x".to_owned(),
            to,
        };
        let freed = Change::Freed {
            resource: "x".to_owned(),
        };
        assert_eq!(arb.take_changes(), vec![granted(A), freed, granted(B)]);
        assert_eq!(arb.take_changes(), Vec::new());
    }

    #[test]
    fn session_waits_and_resource_waits_form_one_graph() {
        let mut arb = Arbiter::new(HOST);
        // A holds x and waits for session B.
        arb.request(t(A, 1), claim("x"));
        assert_eq!(arb.wait_for_session(t(A, 2), r(B)), Ok(()));
        // B claiming x could never succeed.
        assert_eq!(
            arb.request(t(B, 1), claim("x")),
            vec![answer(
                t(B, 1),
                CoordOutcome::Deadlock {
                    cycle: vec![r(B), r(A), r(B)]
                }
            )]
        );
        // Nor may B wait for it, or for A.
        assert!(matches!(
            arb.request(t(B, 2), wait("x"))[0].outcome,
            CoordOutcome::Deadlock { .. }
        ));
        assert_eq!(
            arb.wait_for_session(t(B, 3), r(A)),
            Err(CoordOutcome::Deadlock {
                cycle: vec![r(B), r(A), r(B)]
            })
        );
        // C is outside the cycle: it just finds x busy.
        assert_eq!(
            arb.request(t(C, 1), claim("x")),
            vec![answer(t(C, 1), CoordOutcome::Busy { holder: A })]
        );
        // Once A's wait is over, B may wait for A.
        arb.session_waited(t(A, 2));
        assert_eq!(arb.wait_for_session(t(B, 3), r(A)), Ok(()));
        // A session never waits for itself.
        assert!(arb.wait_for_session(t(C, 2), r(C)).is_err());
    }

    #[test]
    fn a_chase_stops_where_the_waits_leave_the_host() {
        const ELSEWHERE: DeviceId = DeviceId::from_static("d14");
        let far = |session| SessionRef {
            host: ELSEWHERE,
            session,
        };
        let mut arb = Arbiter::new(HOST);
        // A holds x and waits for a session on another host; B waits for x.
        arb.request(t(A, 1), claim("x"));
        assert_eq!(arb.wait_for_session(t(A, 2), far(C)), Ok(()));
        assert_eq!(arb.request(t(B, 1), wait("x")), Vec::new());
        // From B the waits lead off the host by way of A.
        assert_eq!(
            arb.chase(r(B), far(B), &[], Waits::All),
            Chase::Open(vec![vec![r(B), r(A), far(C)]])
        );
        // Not past where a probe has been.
        assert_eq!(
            arb.chase(r(B), far(B), &[r(A)], Waits::All),
            Chase::Open(Vec::new())
        );
        // A probe from the far session C finds the way back to it.
        assert_eq!(
            arb.chase(r(B), far(C), &[], Waits::All),
            Chase::Cycle(vec![r(B), r(A), far(C)])
        );
        // On its own, the arbiter sees no cycle through the other host.
        assert_eq!(
            arb.request(t(C, 1), claim("x")),
            vec![answer(t(C, 1), CoordOutcome::Busy { holder: A })]
        );
    }

    #[test]
    fn a_proposed_wait_is_seen_by_new_waits_only() {
        const ELSEWHERE: DeviceId = DeviceId::from_static("d14");
        let far = SessionRef {
            host: ELSEWHERE,
            session: C,
        };
        // Where a probe started.
        let origin = SessionRef {
            host: ELSEWHERE,
            session: B,
        };
        let mut arb = Arbiter::new(HOST);
        // A's wait for the far C is being admitted.
        arb.propose(t(A, 1), far);
        assert_eq!(
            arb.chase(r(A), origin, &[], Waits::All),
            Chase::Open(vec![vec![r(A), far]])
        );
        assert_eq!(
            arb.chase(r(A), origin, &[], Waits::Made),
            Chase::Open(Vec::new())
        );
        assert_eq!(arb.made(), Vec::new());
        // Its probes came back: it is made, or not, by the caller.
        arb.settled(t(A, 1));
        assert_eq!(
            arb.chase(r(A), origin, &[], Waits::All),
            Chase::Open(Vec::new())
        );
        assert_eq!(arb.wait_for_session(t(A, 1), far), Ok(()));
        assert_eq!(arb.made(), vec![(t(A, 1), far)]);
        // A session that is gone proposes nothing.
        arb.propose(t(B, 1), far);
        arb.gone(B);
        assert_eq!(
            arb.chase(r(B), origin, &[], Waits::All),
            Chase::Open(Vec::new())
        );
    }

    #[test]
    fn the_waits_of_a_session_toward_another_are_found() {
        let mut arb = Arbiter::new(HOST);
        arb.request(t(A, 1), claim("x"));
        arb.request(t(A, 2), claim("y"));
        assert_eq!(arb.request(t(B, 3), wait("y")), Vec::new());
        assert_eq!(arb.request(t(B, 1), wait("x")), Vec::new());
        assert_eq!(arb.wait_for_session(t(B, 2), r(A)), Ok(()));
        assert_eq!(arb.wait_for_session(t(B, 4), r(C)), Ok(()));
        assert_eq!(
            arb.edges_toward(B, r(A)),
            vec![
                Edge::Resource(t(B, 1)),
                Edge::Session(t(B, 2)),
                Edge::Resource(t(B, 3)),
            ]
        );
        assert_eq!(arb.edges_toward(A, r(B)), Vec::new());
        let mut made = arb.made();
        made.sort();
        assert_eq!(
            made,
            vec![
                (t(B, 1), r(A)),
                (t(B, 2), r(A)),
                (t(B, 3), r(A)),
                (t(B, 4), r(C))
            ]
        );
    }

    #[test]
    fn a_frozen_session_keeps_what_it_holds() {
        let mut arb = Arbiter::new(HOST);
        arb.request(t(A, 1), claim("x"));
        arb.request(t(B, 1), claim("y"));
        assert_eq!(arb.request(t(A, 2), wait("y")), Vec::new());
        arb.frozen(A);
        assert_eq!(arb.holder("x"), Some(A));
        // A's own wait went with its connection.
        assert_eq!(
            arb.request(t(B, 2), release("y")),
            vec![answer(t(B, 2), CoordOutcome::Released)]
        );
        // It dies at last: x is free.
        assert_eq!(arb.gone(A), Vec::new());
        assert_eq!(arb.holder("x"), None);
    }
}
