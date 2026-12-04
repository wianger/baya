//! `reset-store` deletes exactly the stores another build wrote, and
//! only while nothing uses them.

use core_schema::ids::{SessionId, UnixMillis};
use core_schema::worker::WorkerRecord;
use ipc_local::presence::{Presence, RootLock};
use rusqlite::Connection;
use store_sqlite::{Access, SqliteEventStore, StaleStore, StoreRoot};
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
    conn.execute("UPDATE info SET schema_hash = zeroblob(32)", [])
        .unwrap();
    (dir, root)
}

#[test]
fn deletes_what_another_build_wrote_and_keeps_workspaces() {
    let (dir, root) = data();
    let workspace = dir
        .path()
        .join("workspaces")
        .join("worktrees")
        .join(core_schema::hex::hex(&OLD.0));
    std::fs::create_dir_all(&workspace).unwrap();
    let plan = cockpit_cli::plan(dir.path()).unwrap();
    assert_eq!(
        plan.stale.iter().map(|s| s.store).collect::<Vec<_>>(),
        [StaleStore::Session(OLD)]
    );
    assert_eq!(plan.kept, std::slice::from_ref(&workspace));
    assert!(
        plan.describe().contains("this build: schema"),
        "{}",
        plan.describe()
    );
    // No daemon starts while a reset is planned.
    assert!(RootLock::claim(&dir.path().join("run")).is_err());
    assert_eq!(plan.carry_out().unwrap(), 1);
    assert_eq!(root.session_ids().unwrap(), [NEW]);
    assert!(workspace.exists());
    SqliteEventStore::open(&root, NEW, Access::Reader).unwrap();
    assert_eq!(cockpit_cli::plan(dir.path()).unwrap().stale, []);
}

#[test]
fn refuses_while_cockpitd_runs() {
    let (dir, root) = data();
    let _daemon = RootLock::claim(&dir.path().join("run")).unwrap();
    let err = cockpit_cli::plan(dir.path()).unwrap_err();
    assert!(err.contains("stop cockpitd"), "{err}");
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
    let err = cockpit_cli::plan(dir.path()).unwrap_err();
    assert!(err.contains("pid 4242"), "{err}");
    // A worker of a session that stays is no obstacle.
    drop(worker);
    let _other = Presence::claim(&workers, NEW).unwrap();
    assert_eq!(cockpit_cli::plan(dir.path()).unwrap().stale.len(), 1);
}
