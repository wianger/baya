//! Open sessions (design §2, §4): what `mirror.db` holds shows at once;
//! Bulk pages bring the rest from the host, then Ch1 tails it live from
//! the last event seen. Everything lands in core-reducer, whose join
//! semantics make order and repeats harmless, and in the mirror.

use std::collections::BTreeMap;
use std::sync::Arc;

use core_reducer::{LiveOutcome, Session, SessionView};
use core_schema::bulk::{BulkBody, BulkDown, BulkUp, CHUNK, MAX_UPLOAD};
use core_schema::collab::Liveness;
use core_schema::event::Persisted;
use core_schema::ids::{DeviceId, Seq, SessionId};
use core_schema::live::{LiveBody, LiveDown, LiveUp};

use super::{Dialer, Msg, State, Update, log};

/// Events asked for in one page.
const PAGE: u32 = 512;

/// An open session as the phone shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSession {
    pub host: DeviceId,
    pub session: SessionId,
    pub view: SessionView,
    /// Where it stands with the host.
    pub phase: Phase,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Reading what the phone holds.
    Loading,
    /// Fetching what the host has beyond it.
    Syncing,
    /// Everything the host has, as it happens.
    Live,
    /// Everything the host has; nothing runs it now.
    Settled,
    /// The host is not linked: what the phone holds.
    Offline,
    /// It was deleted on the host.
    Gone,
    Failed(String),
}

/// What the mirror's thread reports.
pub(crate) enum Synced {
    Loaded {
        host: DeviceId,
        session: SessionId,
        events: Result<Vec<Persisted>, String>,
    },
}

struct Open {
    reducer: Session,
    /// The highest `updated_seq` applied.
    seq: Seq,
    phase: Phase,
    dirty: bool,
    /// Events not in the mirror yet.
    unsaved: Vec<Persisted>,
}

/// What a Bulk request was for.
enum Bulk {
    Sync(SessionId),
    Upload(u64),
}

#[derive(Default)]
pub(crate) struct Sessions {
    open: BTreeMap<(DeviceId, SessionId), Open>,
    next: u32,
    bulk: BTreeMap<(DeviceId, u32), Bulk>,
}

impl<D: Dialer> State<D> {
    pub(super) fn open(&mut self, host: DeviceId, session: SessionId) {
        if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
            open.dirty = true;
            self.schedule_flush();
            return;
        }
        self.sessions.open.insert(
            (host, session),
            Open {
                reducer: Session::default(),
                seq: Seq(0),
                phase: Phase::Loading,
                dirty: true,
                unsaved: Vec::new(),
            },
        );
        self.schedule_flush();
        let (mirror, msgs) = (self.mirror.clone(), self.msgs.clone());
        tokio::task::spawn_blocking(move || {
            let events = mirror
                .lock()
                .map_err(|e| e.to_string())
                .and_then(|m| m.events(host, session).map_err(|e| e.to_string()));
            let _ = msgs.send(Msg::Synced(Synced::Loaded {
                host,
                session,
                events,
            }));
        });
    }

    pub(super) fn close_session(&mut self, host: DeviceId, session: SessionId) {
        let Some(mut open) = self.sessions.open.remove(&(host, session)) else {
            return;
        };
        self.save(host, session, std::mem::take(&mut open.unsaved));
        if let Some(link) = self.link(host) {
            let _ = link.live.send(LiveUp::Unwatch { session });
        }
        self.sessions
            .bulk
            .retain(|(h, _), b| !(*h == host && matches!(b, Bulk::Sync(s) if *s == session)));
    }

    pub(super) fn synced(&mut self, synced: Synced) {
        match synced {
            Synced::Loaded {
                host,
                session,
                events,
            } => {
                let Some(open) = self.sessions.open.get_mut(&(host, session)) else {
                    return;
                };
                match events {
                    Ok(events) => {
                        for event in events {
                            fold(open, event);
                        }
                    }
                    // The host has it all: start from nothing.
                    Err(e) => log(&format!("reading the mirror of {session:?}: {e}")),
                }
                open.dirty = true;
                self.schedule_flush();
                self.sync(host, session);
            }
        }
    }

    /// Asks `host` for what follows what the phone holds of `session`.
    fn sync(&mut self, host: DeviceId, session: SessionId) {
        let Some(open) = self.sessions.open.get_mut(&(host, session)) else {
            return;
        };
        let Some(link) = self.hosts.get(&host).and_then(|h| h.link.as_ref()) else {
            set_phase(open, Phase::Offline);
            self.schedule_flush();
            return;
        };
        self.sessions.next = self.sessions.next.wrapping_add(1);
        let id = self.sessions.next;
        let sent = link.bulk.send(BulkUp::Sync {
            id,
            session,
            after: open.seq,
            limit: PAGE,
        });
        if sent.is_ok() {
            self.sessions.bulk.insert((host, id), Bulk::Sync(session));
            set_phase(open, Phase::Syncing);
        }
        self.schedule_flush();
    }

    /// Tails `session` live from the last event the phone has.
    fn watch(&mut self, host: DeviceId, session: SessionId) {
        let Some(open) = self.sessions.open.get(&(host, session)) else {
            return;
        };
        if let Some(link) = self.link(host) {
            let _ = link.live.send(LiveUp::Watch {
                session,
                after: open.seq,
            });
        }
    }

    pub(super) fn bulk(&mut self, host: DeviceId, down: BulkDown) {
        let Some(purpose) = self.sessions.bulk.remove(&(host, down.id)) else {
            return;
        };
        match (purpose, down.body) {
            (Bulk::Sync(session), BulkBody::Page { events, more }) => {
                let Some(open) = self.sessions.open.get_mut(&(host, session)) else {
                    return;
                };
                for event in &events {
                    fold(open, event.clone());
                }
                open.dirty = true;
                self.save(host, session, events);
                self.schedule_flush();
                if more {
                    self.sync(host, session);
                } else {
                    self.watch(host, session);
                }
            }
            (Bulk::Sync(session), BulkBody::Failed(why)) => {
                if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
                    set_phase(open, Phase::Failed(why));
                    self.schedule_flush();
                }
            }
            (Bulk::Upload(ticket), BulkBody::Stored(hash)) => self.tell(Update::Uploaded {
                ticket,
                result: Ok(hash),
            }),
            (Bulk::Upload(ticket), BulkBody::Failed(why)) => self.tell(Update::Uploaded {
                ticket,
                result: Err(why),
            }),
            (purpose, body) => {
                if let Bulk::Upload(ticket) = purpose {
                    self.tell(Update::Uploaded {
                        ticket,
                        result: Err("the host answered something else".to_owned()),
                    });
                }
                log(&format!("{host} answered a Bulk request with {body:?}"));
            }
        }
    }

    pub(super) fn live(&mut self, host: DeviceId, down: LiveDown) {
        let session = match &down {
            LiveDown::Frame(frame) => frame.session,
            LiveDown::CaughtUp { session, .. } | LiveDown::Ended { session, .. } => *session,
        };
        let Some(open) = self.sessions.open.get_mut(&(host, session)) else {
            return;
        };
        match down {
            LiveDown::Frame(frame) => match frame.body {
                LiveBody::Event(event) => {
                    fold(open, event.clone());
                    open.unsaved.push(event);
                }
                body => {
                    let reducer = std::mem::take(&mut open.reducer);
                    let (reducer, outcome) = reducer.apply_live(body);
                    open.reducer = reducer;
                    if matches!(outcome, LiveOutcome::NeedSnapshot(_)) {
                        // Watching again brings a fresh snapshot.
                        open.dirty = true;
                        self.watch(host, session);
                        return;
                    }
                }
            },
            LiveDown::CaughtUp { .. } => set_phase(open, Phase::Live),
            LiveDown::Ended { .. } => set_phase(open, Phase::Settled),
        }
        open.dirty = true;
        self.schedule_flush();
    }

    /// A session's news on Ch0: one that came back to life is tailed again.
    pub(super) fn session_changed(
        &mut self,
        host: DeviceId,
        session: SessionId,
        liveness: Liveness,
    ) {
        if liveness == Liveness::Live
            && self
                .sessions
                .open
                .get(&(host, session))
                .is_some_and(|o| o.phase == Phase::Settled)
        {
            self.sync(host, session);
        }
    }

    pub(super) fn session_gone(&mut self, host: DeviceId, session: SessionId) {
        if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
            open.unsaved.clear();
            set_phase(open, Phase::Gone);
            self.schedule_flush();
        }
        let mirror = self.mirror.clone();
        tokio::task::spawn_blocking(move || {
            if let Ok(mut mirror) = mirror.lock()
                && let Err(e) = mirror.forget(host, session)
            {
                log(&format!("forgetting {session:?}: {e}"));
            }
        });
    }

    /// The link to `host` is back: every open session of it catches up.
    pub(super) fn relinked(&mut self, host: DeviceId) {
        let open: Vec<SessionId> = self
            .sessions
            .open
            .keys()
            .filter(|(h, _)| *h == host)
            .map(|(_, s)| *s)
            .collect();
        for session in open {
            if self.sessions.open[&(host, session)].phase != Phase::Loading {
                self.sync(host, session);
            }
        }
        self.terms_relinked(host);
    }

    pub(super) fn sessions_unlinked(&mut self, host: DeviceId) {
        for ((h, _), open) in &mut self.sessions.open {
            if *h == host && !matches!(open.phase, Phase::Loading | Phase::Gone) {
                set_phase(open, Phase::Offline);
            }
        }
        let gone: Vec<(DeviceId, u32)> = self
            .sessions
            .bulk
            .keys()
            .filter(|(h, _)| *h == host)
            .copied()
            .collect();
        for key in gone {
            if let Some(Bulk::Upload(ticket)) = self.sessions.bulk.remove(&key) {
                self.tell(Update::Uploaded {
                    ticket,
                    result: Err("the link to the host ended".to_owned()),
                });
            }
        }
        self.schedule_flush();
    }

    pub(super) fn upload(&mut self, host: DeviceId, ticket: u64, mime: String, bytes: &[u8]) {
        let size = bytes.len() as u64;
        if size > MAX_UPLOAD {
            return self.tell(Update::Uploaded {
                ticket,
                result: Err(format!("{size} bytes is more than {MAX_UPLOAD}")),
            });
        }
        let Some(link) = self.hosts.get(&host).and_then(|h| h.link.as_ref()) else {
            return self.tell(Update::Uploaded {
                ticket,
                result: Err(format!("{host} is not linked")),
            });
        };
        self.sessions.next = self.sessions.next.wrapping_add(1);
        let id = self.sessions.next;
        let mut sent = link.bulk.send(BulkUp::Put { id, mime, size }).is_ok();
        for chunk in bytes.chunks(CHUNK) {
            sent &= link
                .bulk
                .send(BulkUp::PutChunk {
                    id,
                    bytes: chunk.to_vec(),
                })
                .is_ok();
        }
        if sent {
            self.sessions.bulk.insert((host, id), Bulk::Upload(ticket));
        } else {
            self.tell(Update::Uploaded {
                ticket,
                result: Err("the link to the host ended".to_owned()),
            });
        }
    }

    /// Writes `events` into the mirror, off the engine's thread.
    fn save(&self, host: DeviceId, session: SessionId, events: Vec<Persisted>) {
        if events.is_empty() {
            return;
        }
        let mirror = self.mirror.clone();
        tokio::task::spawn_blocking(move || {
            if let Ok(mut mirror) = mirror.lock()
                && let Err(e) = mirror.apply(host, session, &events)
            {
                log(&format!("mirroring {session:?}: {e}"));
            }
        });
    }

    pub(super) fn flush_sessions(&mut self) {
        let mut told = Vec::new();
        let mut saves = Vec::new();
        for ((host, session), open) in &mut self.sessions.open {
            if !std::mem::take(&mut open.dirty) {
                continue;
            }
            if !open.unsaved.is_empty() {
                saves.push((*host, *session, std::mem::take(&mut open.unsaved)));
            }
            told.push(OpenSession {
                host: *host,
                session: *session,
                view: open.reducer.view(),
                phase: open.phase.clone(),
            });
        }
        for (host, session, events) in saves {
            self.save(host, session, events);
        }
        for open in told {
            self.tell(Update::Session(Arc::new(open)));
        }
    }
}

fn fold(open: &mut Open, event: Persisted) {
    open.seq = open.seq.max(event.updated_seq);
    open.reducer = std::mem::take(&mut open.reducer).reduce(event);
}

fn set_phase(open: &mut Open, phase: Phase) {
    if open.phase != phase {
        open.phase = phase;
        open.dirty = true;
    }
}
