//! `reset-store` deletes exactly the stores another build wrote, and
//! only while nothing uses them.

use core_schema::ids::{SessionId, UnixMillis};
use core_schema::worker::WorkerRecord;
use ipc_local::presence::{Presence, RootLock};
use rusqlite::Connection;
use store_sqlite::{Access, SqliteEventStore, StoreRoot};
use testkit::contract;

const OLD: SessionId = SessionId([0x01; 16]);
const NEW: SessionId = SessionId([0x02; 16]);

fn data() -> (tempfile::TempDir, StoreRoot) {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    for id in [OLD, NEW] {
        drop(SqliteEventStore::create(&root, &contract::origin(id)).unwrap());
    }
    let conn = Connection::open(root.session_path(OLD)).unwrap();
    conn.execute("UPDATE info SET events_hash = zeroblob(32)", [])
        .unwrap();
    (dir, root)
}

#[test]
fn deletes_what_another_build_wrote_and_its_snapshots_and_keeps_worktrees() {
    let (dir, root) = data();
    let workspace = |kind: &str, id: SessionId| {
        let path = dir
            .path()
            .join("workspaces")
            .join(kind)
            .join(core_schema::hex::hex(&id.0));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("work.txt"), "edited").unwrap();
        path
    };
    let worktree = workspace("worktrees", OLD);
    let snapshot = workspace("snapshots", OLD);
    let kept_snapshot = workspace("snapshots", NEW);
    let plan = collie_cli::plan(dir.path()).unwrap();
    assert_eq!(
        plan.stale.iter().map(|s| s.session).collect::<Vec<_>>(),
        [OLD]
    );
    assert_eq!(plan.kept, std::slice::from_ref(&worktree));
    assert_eq!(plan.snapshots, std::slice::from_ref(&snapshot));
    let told = plan.describe();
    assert!(told.contains("this build: events"), "{told}");
    assert!(
        told.contains(&format!(
            "Their snapshots, deleted with them:\n  {}",
            snapshot.display()
        )),
        "{told}"
    );
    assert!(
        told.contains(&format!(
            "Their worktrees, kept with any work in them:\n  {}",
            worktree.display()
        )),
        "{told}"
    );
    // No daemon starts while a reset is planned.
    assert!(RootLock::claim(&dir.path().join("run")).is_err());
    assert_eq!(plan.carry_out(dir.path()).unwrap(), 1);
    assert_eq!(root.session_ids().unwrap(), [NEW]);
    assert!(worktree.join("work.txt").exists());
    assert!(!snapshot.exists());
    assert!(kept_snapshot.exists());
    SqliteEventStore::open(&root, NEW, Access::Reader).unwrap();
    assert_eq!(collie_cli::plan(dir.path()).unwrap().stale, []);
}

#[test]
fn refuses_while_collied_runs() {
    let (dir, root) = data();
    let _daemon = RootLock::claim(&dir.path().join("run")).unwrap();
    let err = collie_cli::plan(dir.path()).unwrap_err();
    assert!(err.contains("stop collied"), "{err}");
    assert_eq!(root.session_ids().unwrap(), [OLD, NEW]);
}

#[test]
fn refuses_while_a_worker_runs_a_stale_session() {
    let (dir, _root) = data();
    let workers = dir.path().join("run").join("workers");
    let worker = Presence::claim(&workers, OLD).unwrap();
    worker
        .publish(&WorkerRecord {
            endpoint: "/run/old.sock".to_owned(),
            pid: 4242,
            started_at: UnixMillis(1),
        })
        .unwrap();
    let err = collie_cli::plan(dir.path()).unwrap_err();
    assert!(err.contains("pid 4242"), "{err}");
    // A worker of a session that stays is no obstacle.
    drop(worker);
    let _other = Presence::claim(&workers, NEW).unwrap();
    assert_eq!(collie_cli::plan(dir.path()).unwrap().stale.len(), 1);
}

/// A worker that starts on a stale session between the plan and its
/// carrying out keeps its store: nothing is deleted.
#[test]
fn a_worker_started_after_the_plan_keeps_its_store() {
    let (dir, root) = data();
    let plan = collie_cli::plan(dir.path()).unwrap();
    assert_eq!(plan.stale.len(), 1);
    let worker = Presence::claim(&dir.path().join("run").join("workers"), OLD).unwrap();
    let err = plan.carry_out(dir.path()).unwrap_err();
    assert!(err.contains("a worker started on it since"), "{err}");
    assert!(root.session_path(OLD).exists());
    drop(worker);
    // Shown again and carried out, it goes.
    let plan = collie_cli::plan(dir.path()).unwrap();
    assert_eq!(plan.carry_out(dir.path()), Ok(1));
    assert!(!root.session_path(OLD).exists());
}

/// A store that went stale after the plan was shown is not deleted unseen.
#[test]
fn stores_that_changed_since_they_were_shown_are_left() {
    let (dir, root) = data();
    let plan = collie_cli::plan(dir.path()).unwrap();
    let conn = Connection::open(root.session_path(NEW)).unwrap();
    conn.execute("UPDATE info SET events_hash = zeroblob(32)", [])
        .unwrap();
    drop(conn);
    let err = plan.carry_out(dir.path()).unwrap_err();
    assert!(err.contains("changed since they were shown"), "{err}");
    assert!(root.session_path(OLD).exists() && root.session_path(NEW).exists());
}

/// The runs another build wrote go; the sessions of this build stay.
#[test]
fn deletes_runs_another_build_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    drop(SqliteEventStore::create(&root, &contract::origin(NEW)).unwrap());
    drop(store_sqlite::SqliteRecords::open(&root).unwrap());
    assert!(collie_cli::plan(dir.path()).unwrap().is_empty());

    let conn = Connection::open(root.records_path()).unwrap();
    conn.execute("UPDATE info SET records_hash = zeroblob(32)", [])
        .unwrap();
    drop(conn);
    let plan = collie_cli::plan(dir.path()).unwrap();
    assert!(!plan.is_empty());
    assert!(
        plan.describe()
            .contains("the parallel runs (not their sessions)")
    );
    assert_eq!(plan.carry_out(dir.path()).unwrap(), 1);
    assert!(!root.records_path().exists());
    assert_eq!(root.session_ids().unwrap(), [NEW]);
    assert!(collie_cli::plan(dir.path()).unwrap().is_empty());
}
