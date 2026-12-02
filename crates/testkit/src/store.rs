use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use core_ports::{
    BlobStore, Clock as _, EventStore, IndexStore, PortError, PortResult, SearchHit, SessionEntry,
    SessionMeta,
};
use core_schema::event::{BlobRef, EventKey, Persisted};
use core_schema::ids::{BlobHash, MessageId, Seq, SessionId, UnixMillis};

use crate::clock::ManualClock;

#[derive(Clone, Debug, Default)]
struct Log {
    events: BTreeMap<EventKey, Persisted>,
    meta: Option<SessionMeta>,
}

/// One session's log with the same contract the SQLite store must meet.
#[derive(Clone, Debug, Default)]
pub struct MemEventStore(Arc<Mutex<Log>>);

impl EventStore for MemEventStore {
    async fn write(&self, events: Vec<Persisted>, meta: SessionMeta) -> PortResult<()> {
        let mut guard = self.0.lock().unwrap();
        // Validate the whole batch first: a write is all or nothing.
        let mut staged = guard.events.clone();
        for event in events {
            let key = event.event.key();
            if let Some(existing) = staged.get(&key) {
                if event.updated_seq <= existing.updated_seq {
                    return Err(PortError::Refused(format!(
                        "{key:?}: updated_seq does not advance"
                    )));
                }
                if event.created_seq != existing.created_seq {
                    return Err(PortError::Refused(format!("{key:?}: created_seq changed")));
                }
            }
            staged.insert(key, event);
        }
        *guard = Log {
            events: staged,
            meta: Some(meta),
        };
        Ok(())
    }

    async fn read_since(&self, after: Seq, limit: u32) -> PortResult<Vec<Persisted>> {
        let guard = self.0.lock().unwrap();
        let mut out: Vec<Persisted> = guard
            .events
            .values()
            .filter(|p| p.updated_seq > after)
            .cloned()
            .collect();
        out.sort_by_key(|p| p.updated_seq);
        out.truncate(limit as usize);
        Ok(out)
    }

    async fn meta(&self) -> PortResult<Option<SessionMeta>> {
        Ok(self.0.lock().unwrap().meta)
    }

    async fn max_updated_seq(&self) -> PortResult<Option<Seq>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .events
            .values()
            .map(|p| p.updated_seq)
            .max())
    }
}

#[derive(Debug, Default)]
struct Index {
    sessions: BTreeMap<SessionId, SessionEntry>,
    text: BTreeMap<(SessionId, MessageId), String>,
}

/// Index with case-insensitive substring search instead of FTS5.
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
        Ok(())
    }

    async fn sessions(&self) -> PortResult<Vec<SessionEntry>> {
        Ok(self.0.lock().unwrap().sessions.values().cloned().collect())
    }

    async fn index_text(
        &self,
        session: SessionId,
        messages: Vec<(MessageId, String)>,
    ) -> PortResult<()> {
        let mut index = self.0.lock().unwrap();
        for (message, text) in messages {
            index.text.insert((session, message), text);
        }
        Ok(())
    }

    async fn search(&self, query: &str, limit: u32) -> PortResult<Vec<SearchHit>> {
        let needle = query.to_lowercase();
        Ok(self
            .0
            .lock()
            .unwrap()
            .text
            .iter()
            .filter(|(_, text)| text.to_lowercase().contains(&needle))
            .take(limit as usize)
            .map(|((session, message), text)| SearchHit {
                session: *session,
                message: message.clone(),
                snippet: text.chars().take(80).collect(),
            })
            .collect())
    }
}

type StoredBlob = (Vec<u8>, UnixMillis);

/// Content-addressed blobs keyed by BLAKE3, stamped with a [`ManualClock`].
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

    async fn get(&self, hash: BlobHash, size: u64) -> PortResult<Vec<u8>> {
        let bytes = self
            .blobs
            .lock()
            .unwrap()
            .get(&hash)
            .map(|(b, _)| b.clone())
            .ok_or(PortError::NotFound)?;
        if bytes.len() as u64 > size {
            return Err(PortError::Corrupt(format!(
                "blob is larger than the announced {size} bytes"
            )));
        }
        if blake3::hash(&bytes).as_bytes() != &hash.0 {
            return Err(PortError::Corrupt(
                "blob does not match its hash".to_owned(),
            ));
        }
        Ok(bytes)
    }

    async fn list(&self) -> PortResult<Vec<(BlobHash, UnixMillis)>> {
        Ok(self
            .blobs
            .lock()
            .unwrap()
            .iter()
            .map(|(h, (_, t))| (*h, *t))
            .collect())
    }

    async fn remove(&self, hash: BlobHash) -> PortResult<()> {
        self.blobs
            .lock()
            .unwrap()
            .remove(&hash)
            .map(|_| ())
            .ok_or(PortError::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::event::{Event, StateField};
    use core_schema::ids::{FenceEpoch, TurnId};
    use futures::executor::block_on;

    fn mode(created: u64, updated: u64, name: &str) -> Persisted {
        Persisted {
            created_seq: Seq(created),
            updated_seq: Seq(updated),
            event: Event::StateUpdate(StateField::Mode(name.to_owned())),
        }
    }

    fn meta() -> SessionMeta {
        SessionMeta {
            fence_epoch: FenceEpoch(1),
            next_seq: Seq(10),
            turn: TurnId(0),
        }
    }

    #[test]
    fn event_store_upserts_and_refuses_regressions_atomically() {
        block_on(async {
            let store = MemEventStore::default();
            store
                .write(vec![mode(1, 1, "a"), mode(1, 2, "b")], meta())
                .await
                .unwrap();
            assert_eq!(
                store.read_since(Seq(0), 10).await.unwrap(),
                vec![mode(1, 2, "b")]
            );
            assert!(
                store.write(vec![mode(1, 2, "c")], meta()).await.is_err(),
                "seq must advance"
            );
            assert!(
                store.write(vec![mode(5, 6, "c")], meta()).await.is_err(),
                "created_seq is immutable"
            );
            assert_eq!(store.max_updated_seq().await.unwrap(), Some(Seq(2)));
            assert_eq!(store.meta().await.unwrap(), Some(meta()));
        });
    }

    #[test]
    fn blob_store_enforces_size_and_hash() {
        block_on(async {
            let store = MemBlobStore::new(ManualClock::new(UnixMillis(5)));
            let blob = store
                .put(b"hello".to_vec(), "text/plain".to_owned())
                .await
                .unwrap();
            assert_eq!(blob.size, 5);
            assert_eq!(store.get(blob.hash, 5).await.unwrap(), b"hello");
            assert!(matches!(
                store.get(blob.hash, 4).await,
                Err(PortError::Corrupt(_))
            ));
            assert_eq!(
                store.list().await.unwrap(),
                vec![(blob.hash, UnixMillis(5))]
            );
            store.remove(blob.hash).await.unwrap();
            assert_eq!(store.get(blob.hash, 5).await, Err(PortError::NotFound));
        });
    }

    #[test]
    fn index_search_and_removal() {
        block_on(async {
            let index = MemIndexStore::default();
            let id = SessionId([1; 16]);
            index
                .upsert_session(SessionEntry {
                    id,
                    title: "t".to_owned(),
                    agent: "claude".to_owned(),
                    worktree: "/w".to_owned(),
                    max_updated_seq: Seq(3),
                    updated_at: UnixMillis(0),
                })
                .await
                .unwrap();
            index
                .index_text(
                    id,
                    vec![(MessageId("m".to_owned()), "Refactor the Reducer".to_owned())],
                )
                .await
                .unwrap();
            assert_eq!(index.search("reducer", 10).await.unwrap().len(), 1);
            index.remove_session(id).await.unwrap();
            assert_eq!(index.search("reducer", 10).await.unwrap(), Vec::new());
        });
    }
}
