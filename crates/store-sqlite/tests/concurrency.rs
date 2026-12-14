//! Acceptance (design P2): two workers writing their logs while collied
//! reads them, reconciles and collects garbage, and clients keep opening
//! and reading them, see zero `SQLITE_BUSY`, or any other error.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use core_ports::{EventStore, SessionMeta};
use core_schema::event::{Block, BlockContent, Event, MessageUpsert, Persisted, Role};
use core_schema::ids::{BlockId, FenceEpoch, MessageId, Seq, SessionId, TurnId, UnixMillis};
use futures::executor::block_on;
use store_sqlite::{
    Access, FileBlobStore, SqliteEventStore, SqliteIndexStore, StoreRoot, collect_garbage,
    reconcile,
};

const WRITES: u64 = 1_500;

fn message(seq: u64) -> Persisted {
    Persisted {
        created_seq: Seq(1 + (seq - 1) / 10 * 10),
        updated_seq: Seq(seq),
        event: Event::MessageUpsert(MessageUpsert {
            id: MessageId(format!("m{}", (seq - 1) / 10)),
            role: Role::Agent,
            blocks: vec![Block {
                id: BlockId(0),
                content: BlockContent::Text("y".repeat(usize::try_from(seq % 10 * 100).unwrap())),
            }],
        }),
    }
}

fn worker(root: StoreRoot, id: SessionId) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let store = SqliteEventStore::create(&root, &testkit::contract::origin(id)).unwrap();
        block_on(async {
            for seq in 1..=WRITES {
                let meta = SessionMeta {
                    fence_epoch: FenceEpoch(1),
                    acp_version: 2,
                    agent_session: None,
                    next_seq: Seq(seq + 1),
                    turn: TurnId(0),
                    updated_at: UnixMillis(seq),
                };
                store.write(vec![message(seq)], meta).await.unwrap();
            }
        });
    })
}

#[test]
fn two_workers_and_collied_never_hit_busy() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let ids = [SessionId([1; 16]), SessionId([2; 16])];
    let workers = ids.map(|id| worker(root.clone(), id));
    // Let the workers create their files before collied looks.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while root.session_ids().unwrap().len() < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "workers did not create their logs"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    let done = Arc::new(AtomicBool::new(false));
    let collied = {
        let root = root.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            let index = SqliteIndexStore::open(&root).unwrap();
            let blobs = FileBlobStore::new(root.blobs_dir());
            let mut rounds = 0;
            block_on(async {
                while !done.load(Ordering::Relaxed) {
                    for id in ids {
                        let reader = SqliteEventStore::open(&root, id, Access::Reader).unwrap();
                        let page = reader.read_since(Seq(0), 64, usize::MAX).await.unwrap();
                        let events = page.events;
                        assert!(
                            events
                                .windows(2)
                                .all(|w| w[0].updated_seq < w[1].updated_seq)
                        );
                    }
                    reconcile(&root, &index).await.unwrap();
                    collect_garbage(&root, &blobs, Duration::from_mins(15))
                        .await
                        .unwrap();
                    rounds += 1;
                }
                // A final pass sees both logs complete.
                let report = reconcile(&root, &index).await.unwrap();
                assert_eq!(report.unchanged + report.rebuilt.len(), 2);
                let sessions = core_ports::IndexStore::sessions(&index).await.unwrap();
                assert!(sessions.iter().all(|s| s.max_updated_seq == Seq(WRITES)));
            });
            rounds
        })
    };
    // Clients pulling history: open, read, close, as fast as possible.
    let readers = ids.map(|id| {
        let root = root.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            block_on(async {
                while !done.load(Ordering::Relaxed) {
                    let reader = SqliteEventStore::open(&root, id, Access::Reader).unwrap();
                    reader.max_updated_seq().await.unwrap();
                    reader.read_since(Seq(0), 16, usize::MAX).await.unwrap();
                }
            });
        })
    });
    for w in workers {
        w.join().unwrap();
    }
    done.store(true, Ordering::Relaxed);
    for r in readers {
        r.join().unwrap();
    }
    let rounds = collied.join().unwrap();
    assert!(rounds > 0, "collied ran while the workers wrote");
}
