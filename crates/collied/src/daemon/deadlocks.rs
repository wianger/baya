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
//! the greatest in the cycle. Its host ends its waits toward the next
//! session in the cycle, as deadlocked; what it holds, it keeps. A wait of
//! it forwarded to another host is withdrawn there too, by the number it
//! was asked as.
//!
//! A cycle is acted on only as it was found: if the wait whose probes
//! found it has ended meanwhile, it is not one any more; and of the waits
//! that end, only those already made when the probes went out may be
//! part of it, so a wait made since between the same sessions is left be.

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
        let made = self.arbiter.made();
        let known: BTreeSet<Ticket> = made.iter().map(|(t, _)| *t).collect();
        for (ticket, target) in made {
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
            let known = known.clone();
            tokio::spawn(async move {
                let cycle = probes.await;
                let _ = msgs.send(Msg::Reprobed {
                    ticket,
                    known,
                    cycle,
                });
            });
        }
        self.reprobes.retain(|ticket, _| leaving.contains(ticket));
    }

    /// The background probes of `ticket`'s wait came back.
    pub(super) fn reprobed(
        &mut self,
        ticket: Ticket,
        known: &BTreeSet<Ticket>,
        cycle: Option<Vec<SessionRef>>,
    ) {
        let Some(next) = self.reprobes.get_mut(&ticket) else {
            // The wait ended while its probes were out.
            return;
        };
        next.out = false;
        next.delay = (next.delay * 2).min(REPROBE_MOST);
        next.at = Instant::now() + next.delay;
        next.hops = next.hops.saturating_mul(2);
        let waits = self.arbiter.made().iter().any(|(t, _)| *t == ticket);
        if let Some(cycle) = cycle.filter(|_| waits) {
            self.give_way(cycle, known);
        }
    }

    /// The greatest session of `cycle` (origin first and last) gives way,
    /// if it is this host's: its waits among `known` toward the next.
    fn give_way(&mut self, cycle: Vec<SessionRef>, known: &BTreeSet<Ticket>) {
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
        let mut forwarded = Vec::new();
        for edge in self.arbiter.edges_toward(victim.session, next) {
            let (Edge::Resource(ticket) | Edge::Session(ticket)) = edge;
            if !known.contains(&ticket) {
                continue;
            }
            let ticket = match edge {
                Edge::Resource(ticket) if self.arbiter.withdraw(ticket) => ticket,
                Edge::Session(ticket) if self.waits.remove(&To::Worker(ticket)).is_some() => {
                    self.arbiter.session_waited(ticket);
                    ticket
                }
                Edge::Session(ticket) if self.forwards.contains_key(&ticket) => {
                    if let Some(forward) = self.forwards.remove(&ticket) {
                        forwarded.push(forward.asked);
                    }
                    self.arbiter.session_waited(ticket);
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
        if !forwarded.is_empty()
            && let Some(conn) = self.hosts.get(&next.host).and_then(|p| self.peers.get(p))
        {
            conn.send(Control::Notice(Notice::Withdraw {
                caller: victim,
                target: next,
                cycle,
                asked: forwarded,
            }));
        }
    }

    /// Host `peer`'s session `caller` gave way: its waits for `target`
    /// that it asked as `asked` end.
    pub(super) fn withdrawn(
        &mut self,
        peer: u64,
        caller: SessionRef,
        target: SessionRef,
        cycle: &[SessionRef],
        asked: &[u64],
    ) {
        if target.host != self.host {
            return;
        }
        let ended: Vec<To> = self
            .waits
            .iter()
            .filter(|(to, wait)| {
                matches!(to, To::Peer { peer: p, asked: a, .. } if *p == peer && asked.contains(a))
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
