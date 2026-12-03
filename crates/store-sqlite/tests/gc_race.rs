//! Acceptance (design P2): GC racing a worker deletes nothing it must keep.
//!
//! The dangerous case is a blob that is old and unreferenced exactly when a
//! worker stores it again: GC may be deleting the file while `put`
//! refreshes it. The worker here does that thousands of times on a small
//! pool while GC sweeps in a tight loop, and checks after every `put` that
//! the blob is readable; it also references fresh blobs, which must all
//! resolve at the end.

use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use core_ports::{BlobStore, EventStore, PortError, SessionMeta};
use core_schema::event::{Event, Persisted};
use core_schema::ids::{BlobHash, FenceEpoch, Seq, SessionId, TurnId, UnixMillis};
use futures::executor::block_on;
use store_sqlite::{FileBlobStore, SqliteEventStore, StoreRoot, collect_garbage, read_all};

/// Old blobs nobody stores again: GC must delete them.
const GARBAGE: usize = 30;
/// Blobs the worker makes look old and stores again, over and over.
const POOL: usize = 8;
const ROUNDS: usize = 20_000;
/// Every this many rounds the worker also stores and references a new blob.
const REFERENCE_EVERY: usize = 50;
const GRACE: Duration = Duration::from_secs(5);

fn content(i: usize) -> Vec<u8> {
    format!("blob {i} ").repeat(1 + i % 7).into_bytes()
}

/// Makes a blob look older than the grace period, if it is stored.
fn age(root: &StoreRoot, hash: BlobHash) {
    let old = SystemTime::now() - Duration::from_secs(3600);
    if let Ok(file) = File::options().write(true).open(root.blob_path(hash)) {
        let _ = file.set_modified(old);
    }
}

fn hash(bytes: &[u8]) -> BlobHash {
    BlobHash(*blake3::hash(bytes).as_bytes())
}

#[test]
fn gc_never_deletes_a_blob_it_must_keep() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let blobs = FileBlobStore::new(root.blobs_dir());
    let store =
        SqliteEventStore::create(&root, &testkit::contract::origin(SessionId([3; 16]))).unwrap();

    let garbage: Vec<BlobHash> = (0..GARBAGE)
        .map(|i| {
            let blob = block_on(blobs.put(content(1_000_000 + i), "x/garbage".to_owned())).unwrap();
            age(&root, blob.hash);
            blob.hash
        })
        .collect();

    let done = Arc::new(AtomicBool::new(false));
    let gc = {
        let (root, blobs, done) = (root.clone(), blobs.clone(), done.clone());
        std::thread::spawn(move || {
            let mut swept = 0;
            let mut rounds = 0;
            while !done.load(Ordering::Relaxed) {
                swept += block_on(collect_garbage(&root, &blobs, GRACE)).unwrap();
                rounds += 1;
            }
            (swept, rounds)
        })
    };

    let mut seq = 1;
    block_on(async {
        for round in 0..ROUNDS {
            let bytes = content(2_000_000 + round % POOL);
            age(&root, hash(&bytes));
            let size = bytes.len() as u64;
            let blob = blobs.put(bytes, "x/pool".to_owned()).await.unwrap();
            assert!(
                blobs.get(blob.hash, size).await.is_ok(),
                "round {round}: a blob vanished right after put"
            );
            if round % REFERENCE_EVERY == 0 {
                let blob = blobs.put(content(round), "x/ref".to_owned()).await.unwrap();
                let meta = SessionMeta {
                    fence_epoch: FenceEpoch(1),
                    acp_version: 2,
                    agent_session: None,
                    next_seq: Seq(seq + 1),
                    turn: TurnId(0),
                    updated_at: UnixMillis(seq),
                };
                let persisted = Persisted {
                    created_seq: Seq(seq),
                    updated_seq: Seq(seq),
                    event: Event::BlobRef(blob),
                };
                store.write(vec![persisted], meta).await.unwrap();
                seq += 1;
            }
        }
    });
    done.store(true, Ordering::Relaxed);
    let (swept, gc_rounds) = gc.join().unwrap();
    assert!(gc_rounds > 100, "GC ran concurrently ({gc_rounds} rounds)");
    assert!(
        usize::try_from(swept).unwrap() > GARBAGE,
        "GC really deleted aged pool blobs ({swept}), so it raced put"
    );

    block_on(async {
        // Every reference resolves.
        let refs = read_all(&store).await.unwrap();
        assert_eq!(refs.len(), ROUNDS / REFERENCE_EVERY);
        for persisted in refs {
            let Event::BlobRef(blob) = persisted.event else {
                unreachable!()
            };
            assert!(
                blobs.get(blob.hash, blob.size).await.is_ok(),
                "{:?} lost",
                blob.hash
            );
        }
        // Garbage nobody stored again is really collected.
        collect_garbage(&root, &blobs, GRACE).await.unwrap();
        for hash in &garbage {
            assert_eq!(blobs.get(*hash, 0).await, Err(PortError::NotFound));
        }
    });
}
