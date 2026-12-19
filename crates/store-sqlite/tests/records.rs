//! `records.db`: what is kept is what comes back, across a reopen, runs
//! and shell cleanups alike; a file another build wrote is refused and
//! reported stale.

use core_schema::cleanup::KeptCleanup;
use core_schema::control::ShellCleanup;
use core_schema::ids::{PromptId, RunId, SessionId, TermId, UnixMillis};
use core_schema::run::{Member, Run, Stage};
use futures::executor::block_on;
use rusqlite::Connection;
use store_sqlite::{Deletion, KeptRun, OpenError, SqliteRecords, StoreRoot};

fn run(n: u8, created_at: u64) -> KeptRun {
    KeptRun {
        run: Run {
            run: RunId([n; 16]),
            created_at: UnixMillis(created_at),
            repo: "app".to_owned(),
            base: "0123abcd".repeat(5),
            branch: Some("main".to_owned()),
            prompt: core_schema::run::Excerpt::of("make it faster"),
            cancelled: false,
            members: vec![
                Member {
                    ordinal: 0,
                    agent: "claude".to_owned(),
                    mode: None,
                    session: SessionId([n; 16]),
                    stage: Stage::Waiting,
                },
                Member {
                    ordinal: 1,
                    agent: "codex".to_owned(),
                    mode: Some("plan".to_owned()),
                    session: SessionId([n + 1; 16]),
                    stage: Stage::Failed {
                        why: "no such agent".to_owned(),
                        started: false,
                    },
                },
            ],
        },
        fingerprint: [n; 32],
        prompts: vec![PromptId([n; 16]), PromptId([n + 1; 16])],
    }
}

#[test]
fn runs_are_kept_replaced_and_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let store = SqliteRecords::open(&root).unwrap();
    assert_eq!(block_on(store.all()).unwrap(), []);

    let (late, early) = (run(1, 20), run(2, 10));
    block_on(store.put(late.clone())).unwrap();
    block_on(store.put(early.clone())).unwrap();
    assert_eq!(
        block_on(store.all()).unwrap(),
        [early.clone(), late.clone()]
    );

    let mut started = late.clone();
    started.run.members[0].stage = Stage::Prompted;
    block_on(store.put(started.clone())).unwrap();
    block_on(store.remove(early.run.run)).unwrap();
    block_on(store.remove(RunId([9; 16]))).unwrap();
    drop(store);

    assert_eq!(root.stale_records().unwrap(), None);
    let store = SqliteRecords::open(&root).unwrap();
    assert_eq!(block_on(store.all()).unwrap(), [started]);
}

#[test]
fn cleanups_are_kept_replaced_and_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let store = SqliteRecords::open(&root).unwrap();
    assert_eq!(block_on(store.cleanups()).unwrap(), []);

    let gone = KeptCleanup::asked(SessionId([1; 16]), vec!["a".to_owned()], UnixMillis(5));
    let mut tried = KeptCleanup::asked(SessionId([2; 16]), Vec::new(), UnixMillis(6));
    block_on(store.put_cleanup(gone.clone())).unwrap();
    block_on(store.put_cleanup(tried.clone())).unwrap();
    tried.targets = Some(vec![(TermId(3), "b".to_owned())]);
    tried.add(
        ShellCleanup {
            stopped: vec![TermId(3)],
            ..ShellCleanup::default()
        },
        UnixMillis(7),
        true,
    );
    block_on(store.put_cleanup(tried.clone())).unwrap();
    block_on(store.remove_cleanup(gone.session)).unwrap();
    block_on(store.remove_cleanup(SessionId([9; 16]))).unwrap();
    drop(store);

    let store = SqliteRecords::open(&root).unwrap();
    assert_eq!(block_on(store.cleanups()).unwrap(), [tried]);
}

/// Deletions are kept: intended, then committed for good, or taken back
/// while only intended; a committed one is never taken back.
#[test]
fn deletions_are_intended_committed_and_taken_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let store = SqliteRecords::open(&root).unwrap();
    let (done, undone, again) = (SessionId([1; 16]), SessionId([2; 16]), SessionId([3; 16]));
    for session in [done, undone, again] {
        block_on(store.intend_deletion(session)).unwrap();
    }
    block_on(store.commit_deletion(done)).unwrap();
    block_on(store.cancel_deletion(undone)).unwrap();
    // Taking back, or intending again, what is committed changes nothing.
    block_on(store.cancel_deletion(done)).unwrap();
    block_on(store.intend_deletion(done)).unwrap();
    drop(store);

    let store = SqliteRecords::open(&root).unwrap();
    let mut kept = block_on(store.deletions()).unwrap();
    kept.sort_by_key(|(s, _)| *s);
    assert_eq!(
        kept,
        [(done, Deletion::Committed), (again, Deletion::Intended)]
    );
}

#[test]
fn runs_from_another_build_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    assert_eq!(root.stale_records().unwrap(), None, "none at all");
    drop(SqliteRecords::open(&root).unwrap());
    let conn = Connection::open(root.records_path()).unwrap();
    conn.execute("UPDATE info SET records_hash = zeroblob(32)", [])
        .unwrap();
    drop(conn);

    let stale = root.stale_records().unwrap().expect("stale");
    assert!(stale.found.starts_with("runs 0000"), "{stale:?}");
    assert!(matches!(
        SqliteRecords::open(&root),
        Err(OpenError::VersionMismatch { .. })
    ));
    root.remove_records().unwrap();
    assert!(!root.records_path().exists());
    assert_eq!(
        block_on(SqliteRecords::open(&root).unwrap().all()).unwrap(),
        []
    );
}
