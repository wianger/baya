//! Open sessions (design §2, §4): what `mirror.db` holds shows at once;
//! Bulk pages bring the rest from the host, then Ch1 tails it live from
//! the last event seen. Everything lands in core-reducer, whose join
//! semantics make order and repeats harmless, and in the mirror.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use core_reducer::backlog::Ask;
use core_reducer::{LiveOutcome, Session, ViewChanges};
use core_schema::bulk::{
    BulkBody, BulkDown, BulkUp, CHUNK, FileSource, MAX_FILE_IMAGE, MAX_FILE_TEXT, MAX_PATCH,
    MAX_UPLOAD,
};
use core_schema::collab::Liveness;
use core_schema::event::Persisted;
use core_schema::ids::{BlobHash, DeviceId, Seq, SessionId, TermId};
use core_schema::live::{Ending, LiveBody, LiveDown, LiveUp};
use core_schema::term::{RowId, RowsRefused};

use super::mirror::{Loaded, Writer};
use super::{Dialer, Msg, Patch, PatchOf, State, Update, log};

/// Events asked for in one page.
const PAGE: u32 = 512;

/// An open session as the phone shows it: what changed in its view since
/// the last time it was told (everything, the first time after it opens).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSession {
    pub host: DeviceId,
    pub session: SessionId,
    pub changes: ViewChanges,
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

struct Open {
    reducer: Session,
    /// The view's revision the app was last told.
    told: u64,
    /// Every event up to it is applied: the next sync asks for what
    /// follows.
    seq: Seq,
    phase: Phase,
    dirty: bool,
    /// Events not asked of the mirror yet.
    unsaved: Vec<Persisted>,
    /// How long to wait before watching again after the next failed
    /// watch.
    rewatch: Duration,
    /// The number of the watch asked for last: what comes for another
    /// (replaced, or of the session opened before) is dropped.
    watch: u32,
}

/// The first wait before watching a session again after its watch failed;
/// it doubles with each failure, up to [`REWATCH_MOST`].
const REWATCH_FIRST: Duration = Duration::from_secs(1);
const REWATCH_MOST: Duration = Duration::from_secs(30);

impl Open {
    /// Asks the mirror to keep the events it does not have yet: with
    /// them, it holds every event up to [`Open::seq`].
    fn persist(&mut self, mirror: &Writer, host: DeviceId, session: SessionId) {
        if !self.unsaved.is_empty() {
            mirror.save(host, session, std::mem::take(&mut self.unsaved), self.seq);
        }
    }
}

/// The largest blob the phone pulls.
const MAX_FETCH: u64 = 64 * 1024 * 1024;

/// What a Bulk request was for.
enum Bulk {
    Sync(SessionId),
    /// History of a terminal, asked from a row.
    Rows {
        term: TermId,
        from: RowId,
    },
    Upload(u64),
    Fetch {
        ticket: u64,
        hash: BlobHash,
        size: u64,
        bytes: Vec<u8>,
    },
    Patch {
        ticket: u64,
        bytes: Vec<u8>,
    },
    File {
        ticket: u64,
        bytes: Vec<u8>,
    },
}

#[derive(Default)]
pub(crate) struct Sessions {
    open: BTreeMap<(DeviceId, SessionId), Open>,
    next: u32,
    /// The last watch number given: each watch, of any session, its own.
    watches: u32,
    bulk: BTreeMap<(DeviceId, u32), Bulk>,
}

impl<D: Dialer> State<D> {
    pub(super) fn open(&mut self, host: DeviceId, session: SessionId) {
        if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
            // Opened again: the app is told everything again.
            open.told = 0;
            open.dirty = true;
            self.schedule_flush();
            return;
        }
        self.sessions.open.insert(
            (host, session),
            Open {
                reducer: Session::default(),
                told: 0,
                seq: Seq(0),
                phase: Phase::Loading,
                dirty: true,
                unsaved: Vec::new(),
                rewatch: REWATCH_FIRST,
                watch: 0,
            },
        );
        self.schedule_flush();
        self.mirror.load(host, session);
    }

    pub(super) fn close_session(&mut self, host: DeviceId, session: SessionId) {
        let Some(mut open) = self.sessions.open.remove(&(host, session)) else {
            return;
        };
        open.persist(&self.mirror, host, session);
        if let Some(link) = self.link(host) {
            let _ = link.live.send(LiveUp::Unwatch { session });
        }
        self.sessions
            .bulk
            .retain(|(h, _), b| !(*h == host && matches!(b, Bulk::Sync(s) if *s == session)));
    }

    pub(super) fn loaded(&mut self, loaded: Loaded) {
        let Loaded {
            host,
            session,
            found,
        } = loaded;
        let Some(open) = self.sessions.open.get_mut(&(host, session)) else {
            return;
        };
        match found {
            Ok((events, through)) => {
                for event in events {
                    fold(open, event);
                }
                // Events held beyond a gap show, but the sync starts
                // before it.
                open.seq = through;
            }
            // The host has it all: start from nothing.
            Err(e) => log(&format!("reading the mirror of {session:?}: {e}")),
        }
        open.dirty = true;
        self.schedule_flush();
        self.sync(host, session);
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
        self.sessions.watches = self.sessions.watches.wrapping_add(1);
        let watch = self.sessions.watches;
        let Some(open) = self.sessions.open.get_mut(&(host, session)) else {
            return;
        };
        open.watch = watch;
        let after = open.seq;
        if let Some(link) = self.link(host) {
            let _ = link.live.send(LiveUp::Watch {
                session,
                after,
                watch,
            });
        }
    }

    /// Asks `host` for rows of `term`'s history: false if it is not
    /// linked.
    pub(super) fn ask_rows(&mut self, host: DeviceId, term: TermId, ask: Ask) -> bool {
        self.sessions.next = self.sessions.next.wrapping_add(1);
        let id = self.sessions.next;
        let up = BulkUp::Rows {
            id,
            term,
            generation: ask.generation,
            from: ask.from,
            count: ask.count,
        };
        if self.link(host).is_none_or(|l| l.bulk.send(up).is_err()) {
            return false;
        }
        let from = ask.from;
        self.sessions
            .bulk
            .insert((host, id), Bulk::Rows { term, from });
        true
    }

    /// An ID for a Bulk request no other request in flight has.
    pub(super) fn bulk_id(&mut self) -> u32 {
        self.sessions.next = self.sessions.next.wrapping_add(1);
        self.sessions.next
    }

    pub(super) fn bulk(&mut self, host: DeviceId, down: BulkDown) {
        if let Some(fetching) = self.images.take(host, down.id) {
            return self.image_answered((host, down.id), fetching, down.body);
        }
        let Some(purpose) = self.sessions.bulk.remove(&(host, down.id)) else {
            return;
        };
        let other = |body: &BulkBody| {
            log(&format!("{host} answered a Bulk request with {body:?}"));
            "the host answered something else".to_owned()
        };
        match purpose {
            Bulk::Sync(session) => self.page_answered(host, session, down.body),
            Bulk::Rows { term, from } => {
                let answer = match down.body {
                    BulkBody::Rows(rows) => Ok(rows),
                    BulkBody::RowsRefused(refused) => Err(refused),
                    BulkBody::Failed(why) => Err(RowsRefused::Unavailable(why)),
                    body => Err(RowsRefused::Unavailable(other(&body))),
                };
                self.rows_answered(host, term, from, answer);
            }
            Bulk::Upload(ticket) => {
                let result = match down.body {
                    BulkBody::Stored(hash) => Ok(hash),
                    BulkBody::Failed(why) => Err(why),
                    body => Err(other(&body)),
                };
                self.tell(Update::Uploaded { ticket, result });
            }
            Bulk::Fetch {
                ticket,
                hash,
                size,
                bytes,
            } => self.blob_answered((host, down.id), (ticket, hash, size), bytes, down.body),
            Bulk::Patch { ticket, bytes } => {
                self.patch_answered((host, down.id), ticket, bytes, down.body);
            }
            Bulk::File { ticket, bytes } => {
                self.file_answered((host, down.id), ticket, bytes, down.body);
            }
        }
    }

    /// A piece of a file being read, its end, or why it cannot be had.
    fn file_answered(
        &mut self,
        (host, id): (DeviceId, u32),
        ticket: u64,
        mut bytes: Vec<u8>,
        body: BulkBody,
    ) {
        // The most a host sends of a file: an image whole.
        let most = usize::try_from(MAX_FILE_IMAGE)
            .unwrap_or(usize::MAX)
            .max(MAX_FILE_TEXT);
        let result = match body {
            BulkBody::Chunk(chunk) => {
                if bytes.len() + chunk.len() > most {
                    self.cancel_bulk(host, id);
                    Err(format!("the host sent more than {most} bytes"))
                } else {
                    bytes.extend_from_slice(&chunk);
                    self.sessions
                        .bulk
                        .insert((host, id), Bulk::File { ticket, bytes });
                    return;
                }
            }
            BulkBody::FileEnd(end) => Ok((bytes, end)),
            BulkBody::Failed(why) => Err(why),
            other => {
                log(&format!("{host} answered a file with {other:?}"));
                Err("the host answered something else".to_owned())
            }
        };
        self.tell(Update::FileRead { ticket, result });
    }

    /// A page of a session's log, or why it cannot be had.
    fn page_answered(&mut self, host: DeviceId, session: SessionId, body: BulkBody) {
        match body {
            BulkBody::Page { events, more } => {
                let Some(open) = self.sessions.open.get_mut(&(host, session)) else {
                    return;
                };
                for event in &events {
                    fold(open, event.clone());
                }
                open.unsaved.extend(events);
                open.persist(&self.mirror, host, session);
                open.dirty = true;
                self.schedule_flush();
                if more {
                    self.sync(host, session);
                } else {
                    self.watch(host, session);
                }
            }
            BulkBody::Failed(why) => {
                if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
                    set_phase(open, Phase::Failed(why));
                    self.schedule_flush();
                }
            }
            body => log(&format!("{host} answered a page with {body:?}")),
        }
    }

    /// A blob's chunk, its end or why it cannot be had.
    fn blob_answered(
        &mut self,
        (host, id): (DeviceId, u32),
        (ticket, hash, size): (u64, BlobHash, u64),
        mut bytes: Vec<u8>,
        body: BulkBody,
    ) {
        let result = match body {
            BulkBody::Chunk(chunk) => {
                if bytes.len() as u64 + chunk.len() as u64 > size {
                    self.cancel_bulk(host, id);
                    Err(format!("the host sent more than {size} bytes"))
                } else {
                    bytes.extend_from_slice(&chunk);
                    let fetch = Bulk::Fetch {
                        ticket,
                        hash,
                        size,
                        bytes,
                    };
                    self.sessions.bulk.insert((host, id), fetch);
                    return;
                }
            }
            BulkBody::BlobEnd => {
                if bytes.len() as u64 != size {
                    Err(format!("the host sent {} of {size} bytes", bytes.len()))
                } else if blake3::hash(&bytes).as_bytes() != &hash.0 {
                    Err("the blob does not match its hash".to_owned())
                } else {
                    Ok(bytes)
                }
            }
            BulkBody::Failed(why) => Err(why),
            body => {
                log(&format!("{host} answered a blob with {body:?}"));
                Err("the host answered something else".to_owned())
            }
        };
        self.tell(Update::Fetched { ticket, result });
    }

    /// A patch's chunk, its end or why it cannot be had.
    fn patch_answered(
        &mut self,
        (host, id): (DeviceId, u32),
        ticket: u64,
        mut bytes: Vec<u8>,
        body: BulkBody,
    ) {
        match body {
            BulkBody::Chunk(chunk) => {
                if bytes.len() + chunk.len() > MAX_PATCH {
                    self.cancel_bulk(host, id);
                    return self.tell(Update::Patched {
                        ticket,
                        result: Err(format!("the host sent more than {MAX_PATCH} bytes")),
                    });
                }
                bytes.extend_from_slice(&chunk);
                self.sessions
                    .bulk
                    .insert((host, id), Bulk::Patch { ticket, bytes });
            }
            BulkBody::PatchEnd { cut } => self.tell(Update::Patched {
                ticket,
                result: Ok(Patch { text: bytes, cut }),
            }),
            BulkBody::Failed(why) => self.tell(Update::Patched {
                ticket,
                result: Err(why),
            }),
            other => {
                log(&format!("{host} answered a patch with {other:?}"));
                self.tell(Update::Patched {
                    ticket,
                    result: Err("the host answered something else".to_owned()),
                });
            }
        }
    }

    /// Tells whoever waits for `purpose` that it failed.
    fn fail_bulk(&self, purpose: &Bulk, why: &str) {
        match purpose {
            Bulk::Sync(_) | Bulk::Rows { .. } => {}
            Bulk::Upload(ticket) => self.tell(Update::Uploaded {
                ticket: *ticket,
                result: Err(why.to_owned()),
            }),
            Bulk::Fetch { ticket, .. } => self.tell(Update::Fetched {
                ticket: *ticket,
                result: Err(why.to_owned()),
            }),
            Bulk::Patch { ticket, .. } => self.tell(Update::Patched {
                ticket: *ticket,
                result: Err(why.to_owned()),
            }),
            Bulk::File { ticket, .. } => self.tell(Update::FileRead {
                ticket: *ticket,
                result: Err(why.to_owned()),
            }),
        }
    }

    pub(super) fn live(&mut self, host: DeviceId, down: LiveDown) {
        let (session, watch) = match &down {
            LiveDown::Frame(frame) => (frame.session, frame.watch),
            LiveDown::CaughtUp { session, watch, .. } | LiveDown::Ended { session, watch, .. } => {
                (*session, *watch)
            }
        };
        // Only the watch asked for last: one replaced or of an earlier
        // opening may still have frames on their way, past what the phone
        // has synced.
        let Some(open) = self
            .sessions
            .open
            .get_mut(&(host, session))
            .filter(|o| o.watch == watch)
        else {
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
            LiveDown::CaughtUp { .. } => {
                open.rewatch = REWATCH_FIRST;
                set_phase(open, Phase::Live);
            }
            LiveDown::Ended {
                ending: Ending::Stopped,
                ..
            } => {
                set_phase(open, Phase::Settled);
                let seq = open.seq;
                open.dirty = true;
                self.schedule_flush();
                // The host's word that its log went on (it was closed) may
                // have come while the stream was still ending.
                if self
                    .hosts
                    .get(&host)
                    .and_then(|h| h.sessions.get(&session))
                    .is_some_and(|row| row.max_seq > seq)
                {
                    self.sync(host, session);
                }
                return;
            }
            // The worker runs on: the session is not settled, only unseen
            // for a moment. Watched again after a while.
            LiveDown::Ended {
                ending: Ending::Failed(_),
                ..
            } => {
                let after = open.rewatch;
                open.rewatch = (open.rewatch * 2).min(REWATCH_MOST);
                set_phase(open, Phase::Syncing);
                let msgs = self.msgs.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(after).await;
                    let _ = msgs.send(Msg::Rewatch { host, session });
                });
            }
        }
        open.dirty = true;
        self.schedule_flush();
    }

    /// A failed watch's wait is over: watched again, if still open and not
    /// settled meanwhile.
    pub(super) fn rewatch(&mut self, host: DeviceId, session: SessionId) {
        if self
            .sessions
            .open
            .get(&(host, session))
            .is_some_and(|o| o.phase == Phase::Syncing)
        {
            self.watch(host, session);
        }
    }

    /// A session's news on Ch0: a settled one is read on when it came back
    /// to life, or its log went on without a worker (it was closed).
    pub(super) fn session_changed(
        &mut self,
        host: DeviceId,
        row: &core_schema::control::HostSession,
    ) {
        if self.sessions.open.get(&(host, row.id)).is_some_and(|o| {
            o.phase == Phase::Settled && (row.liveness == Liveness::Live || row.max_seq > o.seq)
        }) {
            self.sync(host, row.id);
        }
    }

    pub(super) fn session_gone(&mut self, host: DeviceId, session: SessionId) {
        if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
            open.unsaved.clear();
            set_phase(open, Phase::Gone);
            self.schedule_flush();
        }
        self.mirror.forget(host, session);
    }

    /// The whole of `host`'s sessions, as it told them: any other it had is
    /// gone, also one deleted while the phone was away.
    pub(super) fn sessions_told(&mut self, host: DeviceId, all: BTreeSet<SessionId>) {
        let gone: Vec<SessionId> = self
            .sessions
            .open
            .keys()
            .filter(|(h, s)| *h == host && !all.contains(s))
            .map(|(_, s)| *s)
            .collect();
        for session in gone {
            if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
                open.unsaved.clear();
                set_phase(open, Phase::Gone);
                self.schedule_flush();
            }
        }
        self.mirror.retain(host, all);
    }

    /// `host` is forgotten: its open sessions are gone, and the mirror
    /// keeps nothing of it.
    pub(super) fn host_forgotten(&mut self, host: DeviceId, sessions: Vec<SessionId>) {
        for session in sessions {
            if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
                open.unsaved.clear();
                set_phase(open, Phase::Gone);
                self.schedule_flush();
            }
        }
        self.mirror.retain(host, BTreeSet::new());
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
            if let Some(open) = self.sessions.open.get_mut(&(host, session)) {
                // What streamed before the link went may since have been
                // replaced; the watch after the sync brings what is live.
                open.reducer = std::mem::take(&mut open.reducer).without_live();
                open.dirty = true;
                if open.phase != Phase::Loading {
                    self.sync(host, session);
                }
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
            if let Some(purpose) = self.sessions.bulk.remove(&key) {
                self.fail_bulk(&purpose, "the link to the host ended");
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

    pub(super) fn fetch(&mut self, host: DeviceId, ticket: u64, hash: BlobHash, size: u64) {
        if size > MAX_FETCH {
            return self.tell(Update::Fetched {
                ticket,
                result: Err(format!("{size} bytes is more than {MAX_FETCH}")),
            });
        }
        let Some(link) = self.hosts.get(&host).and_then(|h| h.link.as_ref()) else {
            return self.tell(Update::Fetched {
                ticket,
                result: Err(format!("{host} is not linked")),
            });
        };
        self.sessions.next = self.sessions.next.wrapping_add(1);
        let id = self.sessions.next;
        if link.bulk.send(BulkUp::Blob { id, hash, size }).is_ok() {
            let bytes = Vec::with_capacity(usize::try_from(size.min(1 << 20)).unwrap_or(0));
            self.sessions.bulk.insert(
                (host, id),
                Bulk::Fetch {
                    ticket,
                    hash,
                    size,
                    bytes,
                },
            );
        } else {
            self.tell(Update::Fetched {
                ticket,
                result: Err("the link to the host ended".to_owned()),
            });
        }
    }

    pub(super) fn fetch_patch(&mut self, host: DeviceId, ticket: u64, patch: PatchOf) {
        let Some(link) = self.hosts.get(&host).and_then(|h| h.link.as_ref()) else {
            return self.tell(Update::Patched {
                ticket,
                result: Err(format!("{host} is not linked")),
            });
        };
        self.sessions.next = self.sessions.next.wrapping_add(1);
        let id = self.sessions.next;
        let up = BulkUp::Patch {
            id,
            session: patch.session,
            at: patch.at,
            path: patch.path,
            from: patch.from,
        };
        if link.bulk.send(up).is_ok() {
            let bytes = Vec::new();
            self.sessions
                .bulk
                .insert((host, id), Bulk::Patch { ticket, bytes });
        } else {
            self.tell(Update::Patched {
                ticket,
                result: Err("the link to the host ended".to_owned()),
            });
        }
    }

    pub(super) fn read_file(
        &mut self,
        host: DeviceId,
        ticket: u64,
        source: FileSource,
        around: Option<u32>,
    ) {
        let Some(link) = self.hosts.get(&host).and_then(|h| h.link.as_ref()) else {
            return self.tell(Update::FileRead {
                ticket,
                result: Err(format!("{host} is not linked")),
            });
        };
        self.sessions.next = self.sessions.next.wrapping_add(1);
        let id = self.sessions.next;
        if link.bulk.send(BulkUp::File { id, source, around }).is_ok() {
            let bytes = Vec::new();
            self.sessions
                .bulk
                .insert((host, id), Bulk::File { ticket, bytes });
        } else {
            self.tell(Update::FileRead {
                ticket,
                result: Err("the link to the host ended".to_owned()),
            });
        }
    }

    pub(super) fn cancel_fetch(&mut self, ticket: u64) {
        if let Some((host, id)) = self.images.original(ticket) {
            return self.cancel_bulk(host, id);
        }
        let Some(&(host, id)) = self.sessions.bulk.iter().find_map(|(key, bulk)| {
            matches!(
                bulk,
                Bulk::Fetch { ticket: t, .. }
                    | Bulk::Patch { ticket: t, .. }
                    | Bulk::File { ticket: t, .. } if *t == ticket
            )
            .then_some(key)
        }) else {
            return;
        };
        self.sessions.bulk.remove(&(host, id));
        self.cancel_bulk(host, id);
    }

    /// Asks `host` to send no more for Bulk request `id`.
    pub(super) fn cancel_bulk(&self, host: DeviceId, id: u32) {
        if let Some(link) = self.hosts.get(&host).and_then(|h| h.link.as_ref()) {
            let _ = link.bulk.send(BulkUp::Cancel { id });
        }
    }

    pub(super) fn flush_sessions(&mut self) {
        let mut told = Vec::new();
        for ((host, session), open) in &mut self.sessions.open {
            if !std::mem::take(&mut open.dirty) {
                continue;
            }
            open.persist(&self.mirror, *host, *session);
            let changes = open.reducer.changes_since(open.told);
            open.told = changes.rev;
            told.push(OpenSession {
                host: *host,
                session: *session,
                changes,
                phase: open.phase.clone(),
            });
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

/// Moves `open` to `phase`; a session deleted on its host stays gone,
/// whatever answers about it are still on their way.
fn set_phase(open: &mut Open, phase: Phase) {
    if open.phase != phase && open.phase != Phase::Gone {
        open.phase = phase;
        open.dirty = true;
    }
}
