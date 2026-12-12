//! Deadlocks found after their waits were made.
//!
//! A new wait is probed before it is made, but a cycle can still close
//! later: through a host that was out of reach, past a probe's hops, or
//! while its probes were out. So every wait of this host whose chain of
//! waits leaves the host is probed again in the background, two seconds
//! after it is made and then twice as long after each time, up to a minute,
//! each time going twice as far. These probes follow only waits already
//! made.
//!
//! One session gives way per cycle, the same one whichever host finds it:
//! the greatest in the cycle. Its host ends every wait it has toward the
//! next session in the cycle, as deadlocked; what it holds, it keeps. A wait
//! of it forwarded to another host is withdrawn there too.

use std::collections::BTreeSet;
use std::time::Duration;

use core_ports::WorkerIpc;
use core_schema::collab::SessionRef;
use core_schema::control::{Control, Notice, PROBE_HOPS};
use core_schema::worker::CoordOutcome;
use tokio::time::Instant;

use super::{Daemon, Msg, To};
use crate::arbiter::{Chase, Edge, Ticket, Waits};

/// How long after a wait is made it is probed again, the first time.
const REPROBE_FIRST: Duration = Duration::from_secs(2);
/// The longest between two probes of one wait.
const REPROBE_MOST: Duration = Duration::from_secs(60);

/// When a wait of this host is probed again next.
pub(super) struct Reprobe {
    at: Instant,
    delay: Duration,
    hops: u8,
    /// Its probes are out.
    out: bool,
}

impl<I> Daemon<I>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
{
    /// Probes again each wait that is due.
    pub(super) fn reprobe(&mut self) {
        let now = Instant::now();
        let mut leaving = BTreeSet::new();
        for (ticket, target) in self.arbiter.made() {
            let origin = self.me(ticket.session);
            let paths = match self.arbiter.chase(target, origin, &[], Waits::Made) {
                Chase::Open(paths) if !paths.is_empty() => paths,
                // Here alone, or a cycle the arbiter never let close.
                Chase::Open(_) | Chase::Cycle(_) => continue,
            };
            leaving.insert(ticket);
            let next = self.reprobes.entry(ticket).or_insert(Reprobe {
                at: now + REPROBE_FIRST,
                delay: REPROBE_FIRST,
                hops: PROBE_HOPS,
                out: false,
            });
            if next.out || next.at > now {
                continue;
            }
            next.out = true;
            let hops = next.hops;
            let probes = self.probe(origin, &[origin], paths, hops, Waits::Made);
            let msgs = self.msgs.clone();
            tokio::spawn(async move {
                let cycle = probes.await;
                let _ = msgs.send(Msg::Reprobed { ticket, cycle });
            });
        }
        self.reprobes.retain(|ticket, _| leaving.contains(ticket));
    }

    /// The background probes of `ticket`'s wait came back.
    pub(super) fn reprobed(&mut self, ticket: Ticket, cycle: Option<Vec<SessionRef>>) {
        if let Some(next) = self.reprobes.get_mut(&ticket) {
            next.out = false;
            next.delay = (next.delay * 2).min(REPROBE_MOST);
            next.at = Instant::now() + next.delay;
            next.hops = next.hops.saturating_mul(2);
        }
        if let Some(cycle) = cycle {
            self.give_way(cycle);
        }
    }

    /// The greatest session of `cycle` (origin first and last) gives way,
    /// if it is this host's.
    fn give_way(&mut self, cycle: Vec<SessionRef>) {
        let ring = match cycle.split_last() {
            Some((last, ring)) if ring.first() == Some(last) => ring,
            _ => &cycle[..],
        };
        let Some((at, &victim)) = ring.iter().enumerate().max_by_key(|(_, s)| **s) else {
            return;
        };
        if victim.host != self.host {
            return;
        }
        let next = ring[(at + 1) % ring.len()];
        let mut forwarded = false;
        for edge in self.arbiter.edges_toward(victim.session, next) {
            let ticket = match edge {
                Edge::Resource(ticket) if self.arbiter.withdraw(ticket) => ticket,
                Edge::Session(ticket) if self.waits.remove(&To::Worker(ticket)).is_some() => {
                    self.arbiter.session_waited(ticket);
                    ticket
                }
                Edge::Session(ticket) if self.forwards.remove(&ticket).is_some() => {
                    self.arbiter.session_waited(ticket);
                    forwarded = true;
                    ticket
                }
                Edge::Resource(_) | Edge::Session(_) => continue,
            };
            self.answer(
                To::Worker(ticket),
                CoordOutcome::Deadlock {
                    cycle: cycle.clone(),
                },
            );
        }
        if forwarded && let Some(conn) = self.hosts.get(&next.host).and_then(|p| self.peers.get(p))
        {
            conn.send(Control::Notice(Notice::Withdraw {
                caller: victim,
                target: next,
                cycle,
            }));
        }
    }

    /// Host `peer`'s session `caller` gave way: its waits for `target` end.
    pub(super) fn withdrawn(
        &mut self,
        peer: u64,
        caller: SessionRef,
        target: SessionRef,
        cycle: &[SessionRef],
    ) {
        if target.host != self.host {
            return;
        }
        let ended: Vec<To> = self
            .waits
            .iter()
            .filter(|(to, wait)| {
                matches!(to, To::Peer { peer: p, .. } if *p == peer)
                    && wait.caller == caller
                    && wait.target == target.session
            })
            .map(|(to, _)| *to)
            .collect();
        for to in ended {
            self.waits.remove(&to);
            self.answer(
                to,
                CoordOutcome::Deadlock {
                    cycle: cycle.to_vec(),
                },
            );
        }
    }
}
