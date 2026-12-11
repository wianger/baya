//! Worker presence: locks tell the living from the dead, across processes.

use std::process::{Command, Stdio};
use std::time::Duration;

use core_ports::PortError;
use core_schema::ids::{SessionId, UnixMillis};
use core_schema::worker::WorkerRecord;
use ipc_local::presence::{self, Found, Presence, RootLock};

const CHILD_DIR: &str = "COLLIE_PRESENCE_CHILD_DIR";

fn record(endpoint: &str) -> WorkerRecord {
    WorkerRecord {
        endpoint: endpoint.to_owned(),
        pid: std::process::id(),
        started_at: UnixMillis(1_000),
    }
}

fn claimed(dir: &std::path::Path, session: SessionId, endpoint: &str) -> Presence {
    let claim = Presence::claim(dir, session).unwrap();
    claim.publish(&record(endpoint)).unwrap();
    claim
}

#[test]
fn a_claim_is_found_live_until_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let workers = dir.path().join("run").join("workers");
    let a = SessionId([0xa; 16]);
    let b = SessionId([0xb; 16]);
    let claim = claimed(&workers, a, "/run/a.sock");
    assert!(matches!(
        Presence::claim(&workers, a),
        Err(PortError::Refused(_))
    ));
    let other = Presence::claim(&workers, b).unwrap();
    // Not listening yet.
    assert_eq!(
        presence::probe(&workers, b).unwrap(),
        Found::Starting { session: b }
    );
    other.publish(&record("/run/b.sock")).unwrap();
    assert_eq!(
        presence::scan(&workers).unwrap(),
        vec![
            Found::Live {
                session: a,
                record: record("/run/a.sock")
            },
            Found::Live {
                session: b,
                record: record("/run/b.sock")
            },
        ]
    );
    drop(claim);
    assert_eq!(
        presence::probe(&workers, a).unwrap(),
        Found::Dead { session: a }
    );
    // Claimed again after its worker died.
    let again = claimed(&workers, a, "/run/a2.sock");
    assert_eq!(
        presence::probe(&workers, a).unwrap(),
        Found::Live {
            session: a,
            record: record("/run/a2.sock")
        }
    );
    drop((again, other));
}

#[test]
fn a_lock_without_a_record_is_starting() {
    let dir = tempfile::tempdir().unwrap();
    let session = SessionId([1; 16]);
    let lock = std::fs::File::create(
        dir.path()
            .join(format!("{}.lock", core_schema::hex::hex(&session.0))),
    )
    .unwrap();
    lock.lock().unwrap();
    assert_eq!(
        presence::scan(dir.path()).unwrap(),
        vec![Found::Starting { session }]
    );
    std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();
    lock.unlock().unwrap();
    assert_eq!(
        presence::scan(dir.path()).unwrap(),
        vec![Found::Dead { session }]
    );
}

/// Not a test of its own: the child process of
/// [`a_killed_worker_is_found_dead`], holding a claim until killed.
#[test]
fn child_holds_a_claim() {
    let Ok(dir) = std::env::var(CHILD_DIR) else {
        return;
    };
    let _claim = claimed(dir.as_ref(), SessionId([7; 16]), "/run/child.sock");
    #[expect(clippy::print_stdout, reason = "the parent waits for this line")]
    {
        println!("claimed");
    }
    std::thread::sleep(Duration::from_secs(600));
}

#[test]
fn a_killed_worker_is_found_dead() {
    let dir = tempfile::tempdir().unwrap();
    let session = SessionId([7; 16]);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_holds_a_claim", "--nocapture"])
        .env(CHILD_DIR, dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(
            std::io::BufRead::read_line(&mut stdout, &mut line).unwrap(),
            0,
            "the child exited"
        );
        if line.contains("claimed") {
            break;
        }
    }
    assert!(matches!(
        presence::probe(dir.path(), session).unwrap(),
        Found::Live { record, .. } if record.pid == child.id()
    ));
    // SIGKILL on Linux, TerminateProcess on Windows: no cleanup runs.
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(
        presence::scan(dir.path()).unwrap(),
        vec![Found::Dead { session }]
    );
    assert!(
        !dir.path()
            .join(format!("{}.worker", core_schema::hex::hex(&session.0)))
            .exists(),
        "the dead worker's record is cleaned up"
    );
}

#[test]
fn a_data_directory_has_one_holder_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let run = dir.path().join("run");
    let held = RootLock::claim(&run).unwrap();
    assert!(matches!(RootLock::claim(&run), Err(PortError::Refused(_))));
    drop(held);
    // Other tests here spawn processes: a child forked while the lock was
    // open shares it until its exec closes it, a moment later.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match RootLock::claim(&run) {
            Ok(_) => break,
            Err(PortError::Refused(_)) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("the lock was not released: {e:?}"),
        }
    }
}

#[test]
fn the_data_directorys_holder_is_known_while_it_holds_it() {
    let dir = tempfile::tempdir().unwrap();
    let run = dir.path().join("run");
    assert_eq!(RootLock::holder(&run).unwrap(), None);
    let held = RootLock::claim(&run).unwrap();
    let holder = RootLock::holder(&run).unwrap().expect("held");
    assert_eq!(holder.pid, std::process::id());
    let exe = std::env::current_exe().unwrap();
    assert_eq!(holder.program, exe.file_stem().unwrap().to_string_lossy());
    drop(held);
    // Released: the record left behind names no one, once a child forked
    // meanwhile has let go too (see above).
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while RootLock::holder(&run).unwrap().is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the lock was not released"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
