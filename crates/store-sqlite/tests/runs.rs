//! `runs.db`: what is kept is what comes back, across a reopen; a file
//! another build wrote is refused and reported stale.

use core_schema::ids::{PromptId, RunId, SessionId, UnixMillis};
use core_schema::run::{Member, Run, Stage};
use futures::executor::block_on;
use rusqlite::Connection;
use store_sqlite::{KeptRun, OpenError, SqliteRunStore, StoreRoot};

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
    let store = SqliteRunStore::open(&root).unwrap();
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

    assert_eq!(root.stale_runs().unwrap(), None);
    let store = SqliteRunStore::open(&root).unwrap();
    assert_eq!(block_on(store.all()).unwrap(), [started]);
}

#[test]
fn runs_from_another_build_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    assert_eq!(root.stale_runs().unwrap(), None, "none at all");
    drop(SqliteRunStore::open(&root).unwrap());
    let conn = Connection::open(root.runs_path()).unwrap();
    conn.execute("UPDATE info SET runs_hash = zeroblob(32)", [])
        .unwrap();
    drop(conn);

    let stale = root.stale_runs().unwrap().expect("stale");
    assert!(stale.found.starts_with("runs 0000"), "{stale:?}");
    assert!(matches!(
        SqliteRunStore::open(&root),
        Err(OpenError::VersionMismatch { .. })
    ));
    root.remove_runs().unwrap();
    assert!(!root.runs_path().exists());
    assert_eq!(
        block_on(SqliteRunStore::open(&root).unwrap().all()).unwrap(),
        []
    );
}
