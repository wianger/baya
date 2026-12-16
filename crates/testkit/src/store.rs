use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_ports::{
    BlobStore, Clock as _, EventStore, IndexStore, LogPage, PortError, PortResult, Reached,
    SearchHit, SessionEntry, SessionMeta, SessionOrigin,
};
use core_schema::codec;
use core_schema::collab::SessionRef;
use core_schema::event::{BlobRef, Event, EventKey, Persisted};
use core_schema::ids::{BlobHash, MessageId, Seq, SessionId, UnixMillis};

use crate::clock::ManualClock;

/// Which events a failing write has.
type Picks = fn(&Event) -> bool;

#[derive(Clone, Debug, Default)]
struct Log {
    events: BTreeMap<EventKey, Persisted>,
    meta: Option<SessionMeta>,
    /// A write with an event the test picks fails so, while set: a disk
    /// that is full or gone, at the moment that matters to the test.
    failing: Option<(String, Picks)>,
}

/// One session's log with the same contract the SQLite store must meet
/// (checked by [`contract::event_store`](crate::contract::event_store)).
#[derive(Clone, Debug)]
pub struct MemEventStore {
    origin: SessionOrigin,
    log: Arc<Mutex<Log>>,
}

impl MemEventStore {
    #[must_use]
    pub fn new(origin: SessionOrigin) -> Self {
        Self {
            origin,
            log: Arc::default(),
        }
    }

    /// Makes every write with an event `of` picks fail with `why` from now
    /// on (`|_| true`: every write), or, with `None`, succeed again.
    ///
    /// # Panics
    /// A test holding the log panicked.
    pub fn fail_writes(&self, why: Option<&str>, of: Picks) {
        self.log.lock().unwrap().failing = why.map(|why| (why.to_owned(), of));
    }
}

fn refused(reason: String) -> PortError {
    PortError::Refused(reason)
}

/// Checks that `next` may follow `previous` (design: no field goes back).
pub(crate) fn check_meta(previous: Option<&SessionMeta>, next: &SessionMeta) -> PortResult<()> {
    let Some(previous) = previous else {
        return Ok(());
    };
    if next.fence_epoch < previous.fence_epoch
        || next.next_seq < previous.next_seq
        || next.turn < previous.turn
        || next.updated_at < previous.updated_at
    {
        return Err(refused(format!(
            "meta goes backwards: {previous:?} -> {next:?}"
        )));
    }
    Ok(())
}

impl EventStore for MemEventStore {
    fn origin(&self) -> &SessionOrigin {
        &self.origin
    }

    async fn write(&self, events: Vec<Persisted>, meta: SessionMeta) -> PortResult<()> {
        let mut log = self.log.lock().unwrap();
        if let Some((why, of)) = &log.failing
            && events.iter().any(|p| of(&p.event))
        {
            return Err(PortError::Io(why.clone()));
        }
        check_meta(log.meta.as_ref(), &meta)?;
        // Stage the whole batch: a write is all or nothing.
        let mut staged = log.events.clone();
        let mut used: BTreeSet<Seq> = staged.values().map(|p| p.updated_seq).collect();
        for event in events {
            let key = event.event.key();
            if event.created_seq.0 == 0 || event.created_seq > event.updated_seq {
                return Err(refused(format!(
                    "{key:?}: needs 0 < created_seq <= updated_seq, got {:?} and {:?}",
                    event.created_seq, event.updated_seq
                )));
            }
            if event.updated_seq >= meta.next_seq {
                return Err(refused(format!(
                    "{key:?}: updated_seq {:?} is not below next_seq",
                    event.updated_seq
                )));
            }
            if let Some(existing) = staged.get(&key) {
                if event.updated_seq <= existing.updated_seq {
                    return Err(refused(format!("{key:?}: updated_seq does not advance")));
                }
                if event.created_seq != existing.created_seq {
                    return Err(refused(format!("{key:?}: created_seq changed")));
                }
                used.remove(&existing.updated_seq);
            }
            if !used.insert(event.updated_seq) {
                return Err(refused(format!(
                    "{key:?}: updated_seq {:?} is already used",
                    event.updated_seq
                )));
            }
            staged.insert(key, event);
        }
        log.events = staged;
        log.meta = Some(meta);
        Ok(())
    }

    async fn read_since(&self, after: Seq, limit: u32, bytes: usize) -> PortResult<LogPage> {
        let log = self.log.lock().unwrap();
        let mut after_it: Vec<&Persisted> = log
            .events
            .values()
            .filter(|p| p.updated_seq > after)
            .collect();
        after_it.sort_by_key(|p| p.updated_seq);
        let mut page = LogPage::default();
        let mut taken = 0usize;
        for persisted in after_it {
            let size = codec::encode(&persisted.event).len();
            if page.events.len() == limit as usize
                || (!page.events.is_empty() && taken + size > bytes)
            {
                page.more = true;
                break;
            }
            taken += size;
            page.events.push(persisted.clone());
        }
        Ok(page)
    }

    async fn meta(&self) -> PortResult<Option<SessionMeta>> {
        Ok(self.log.lock().unwrap().meta.clone())
    }

    async fn max_updated_seq(&self) -> PortResult<Option<Seq>> {
        Ok(self
            .log
            .lock()
            .unwrap()
            .events
            .values()
            .map(|p| p.updated_seq)
            .max())
    }

    async fn entity(&self, key: EventKey) -> PortResult<Option<Persisted>> {
        Ok(self.log.lock().unwrap().events.get(&key).cloned())
    }

    async fn latest(&self, limit: u32) -> PortResult<Vec<Persisted>> {
        let log = self.log.lock().unwrap();
        let mut all: Vec<Persisted> = log.events.values().cloned().collect();
        all.sort_by_key(|p| std::cmp::Reverse(p.updated_seq));
        all.truncate(limit as usize);
        Ok(all)
    }

    async fn created_in(&self, from: Seq, to: Seq) -> PortResult<Vec<Persisted>> {
        let log = self.log.lock().unwrap();
        let mut found: Vec<Persisted> = log
            .events
            .values()
            .filter(|p| (from..=to).contains(&p.created_seq))
            .cloned()
            .collect();
        found.sort_by_key(|p| p.created_seq);
        Ok(found)
    }
}

#[derive(Debug, Default)]
struct Index {
    sessions: BTreeMap<SessionId, SessionEntry>,
    text: BTreeMap<(SessionId, MessageId), String>,
    claims: BTreeMap<String, SessionId>,
    deliveries: BTreeMap<(SessionRef, SessionId), Reached>,
}

/// Index with ASCII-case-insensitive substring search, like the trigram
/// FTS5 index.
#[derive(Clone, Debug, Default)]
pub struct MemIndexStore(Arc<Mutex<Index>>);

impl IndexStore for MemIndexStore {
    async fn upsert_session(&self, entry: SessionEntry) -> PortResult<()> {
        self.0.lock().unwrap().sessions.insert(entry.id, entry);
        Ok(())
    }

    async fn remove_session(&self, id: SessionId) -> PortResult<()> {
        let mut index = self.0.lock().unwrap();
        index.sessions.remove(&id).ok_or(PortError::NotFound)?;
        index.text.retain(|(session, _), _| *session != id);
        index
            .deliveries
            .retain(|(caller, target), _| caller.session != id && *target != id);
        Ok(())
    }

    async fn sessions(&self) -> PortResult<Vec<SessionEntry>> {
        let mut out: Vec<SessionEntry> =
            self.0.lock().unwrap().sessions.values().cloned().collect();
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        Ok(out)
    }

    async fn session(&self, id: SessionId) -> PortResult<Option<SessionEntry>> {
        Ok(self.0.lock().unwrap().sessions.get(&id).cloned())
    }

    async fn index_text(
        &self,
        session: SessionId,
        messages: Vec<(MessageId, String)>,
    ) -> PortResult<()> {
        let mut index = self.0.lock().unwrap();
        if !index.sessions.contains_key(&session) {
            return Err(PortError::NotFound);
        }
        for (message, text) in messages {
            index.text.insert((session, message), text);
        }
        Ok(())
    }

    async fn search(&self, query: &str, limit: u32) -> PortResult<Vec<SearchHit>> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let needle = query.to_ascii_lowercase();
        Ok(self
            .0
            .lock()
            .unwrap()
            .text
            .iter()
            .filter_map(|((session, message), text)| {
                let at = text.to_ascii_lowercase().find(&needle)?;
                Some(SearchHit {
                    session: *session,
                    message: message.clone(),
                    snippet: text[at..at + needle.len()].to_owned(),
                })
            })
            .take(limit as usize)
            .collect())
    }

    async fn claims(&self) -> PortResult<Vec<(String, SessionId)>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .claims
            .iter()
            .map(|(r, s)| (r.clone(), *s))
            .collect())
    }

    async fn deliveries(&self) -> PortResult<Vec<(SessionRef, SessionId, Reached)>> {
        let index = self.0.lock().unwrap();
        Ok(index
            .deliveries
            .iter()
            .map(|((caller, target), reached)| (*caller, *target, *reached))
            .collect())
    }

    async fn record_delivery(
        &self,
        caller: SessionRef,
        target: SessionId,
        reached: Reached,
    ) -> PortResult<()> {
        let mut index = self.0.lock().unwrap();
        index.deliveries.insert((caller, target), reached);
        Ok(())
    }

    async fn apply_claims(&self, changes: Vec<(String, Option<SessionId>)>) -> PortResult<()> {
        let claims = &mut self.0.lock().unwrap().claims;
        for (resource, holder) in changes {
            match holder {
                Some(session) => claims.insert(resource, session),
                None => claims.remove(&resource),
            };
        }
        Ok(())
    }

    async fn replace_claims(&self, session: SessionId, resources: Vec<String>) -> PortResult<()> {
        let mut index = self.0.lock().unwrap();
        index.claims.retain(|_, s| *s != session);
        for resource in resources {
            index.claims.insert(resource, session);
        }
        Ok(())
    }
}

type StoredBlob = (Vec<u8>, UnixMillis);

/// Content-addressed blobs keyed by BLAKE3, aged by a [`ManualClock`].
#[derive(Clone, Debug)]
pub struct MemBlobStore {
    blobs: Arc<Mutex<BTreeMap<BlobHash, StoredBlob>>>,
    clock: ManualClock,
}

impl MemBlobStore {
    #[must_use]
    pub fn new(clock: ManualClock) -> Self {
        Self {
            blobs: Arc::default(),
            clock,
        }
    }
}

impl BlobStore for MemBlobStore {
    async fn put(&self, bytes: Vec<u8>, mime: String) -> PortResult<BlobRef> {
        let hash = BlobHash(*blake3::hash(&bytes).as_bytes());
        let size = bytes.len() as u64;
        let now = self.clock.now();
        self.blobs
            .lock()
            .unwrap()
            .entry(hash)
            .or_insert((bytes, now))
            .1 = now;
        Ok(BlobRef {
            hash,
            size,
            mime,
            preview: None,
        })
    }

    async fn keep(&self, hash: BlobHash) -> PortResult<bool> {
        let now = self.clock.now();
        Ok(self
            .blobs
            .lock()
            .unwrap()
            .get_mut(&hash)
            .map(|(_, stored)| *stored = now)
            .is_some())
    }

    async fn get(&self, hash: BlobHash, size: u64) -> PortResult<Vec<u8>> {
        let bytes = self
            .blobs
            .lock()
            .unwrap()
            .get(&hash)
            .map(|(b, _)| b.clone())
            .ok_or(PortError::NotFound)?;
        if bytes.len() as u64 != size {
            return Err(PortError::Corrupt(format!(
                "blob has {} bytes, {size} announced",
                bytes.len()
            )));
        }
        if blake3::hash(&bytes).as_bytes() != &hash.0 {
            return Err(PortError::Corrupt(
                "blob does not match its hash".to_owned(),
            ));
        }
        Ok(bytes)
    }

    async fn sweep(&self, marked: BTreeSet<BlobHash>, grace: Duration) -> PortResult<u32> {
        let grace = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX);
        let now = self.clock.now().0;
        let mut blobs = self.blobs.lock().unwrap();
        let before = blobs.len();
        blobs.retain(|hash, (_, stored)| {
            marked.contains(hash) || now.saturating_sub(stored.0) < grace
        });
        Ok(u32::try_from(before - blobs.len()).unwrap_or(u32::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::ids::SessionId;
    use futures::executor::block_on;

    #[test]
    fn mem_stores_meet_the_contracts() {
        block_on(async {
            let origin = crate::contract::origin(SessionId([1; 16]));
            crate::contract::event_store(&MemEventStore::new(origin)).await;
            crate::contract::index_store(&MemIndexStore::default()).await;
            crate::contract::blob_store(&MemBlobStore::new(ManualClock::new(UnixMillis(5)))).await;
        });
    }

    #[test]
    fn put_refreshes_the_age_sweep_sees() {
        block_on(async {
            let clock = ManualClock::new(UnixMillis(0));
            let store = MemBlobStore::new(clock.clone());
            let blob = store
                .put(b"x".to_vec(), "text/plain".to_owned())
                .await
                .unwrap();
            clock.advance(Duration::from_secs(60));
            store
                .put(b"x".to_vec(), "text/plain".to_owned())
                .await
                .unwrap();
            clock.advance(Duration::from_secs(30));
            let grace = Duration::from_secs(45);
            assert_eq!(store.sweep(BTreeSet::new(), grace).await.unwrap(), 0);
            clock.advance(Duration::from_secs(15));
            assert_eq!(store.sweep(BTreeSet::new(), grace).await.unwrap(), 1);
            assert_eq!(store.get(blob.hash, 1).await, Err(PortError::NotFound));
        });
    }
}
