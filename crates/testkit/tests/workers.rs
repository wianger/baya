//! Real processes (design §6, P5 acceptance): cockpitd, acp-worker and the
//! fake agent, killed the way a user or the OS kills them (SIGKILL on
//! Linux, `TerminateProcess` — Task Manager's "End task" — on Windows).
//!
//! Needs the binaries: run through `cargo xtask e2e`, which builds them and
//! sets `COCKPIT_BIN_DIR`.

mod support;

use core_schema::event::Decision;
use core_schema::hex::hex;
use core_schema::ids::{DeviceId, TurnId};
use core_schema::worker::{WorkerError, WorkerRequest};
use support::{Client, Daemon, Logs, fake, session, start_worker};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn killed_daemons_and_workers_are_found_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let (a, b, c) = (session(0xa), session(0xb), session(0xc));

    let daemon = Daemon::start(root);
    let _worker_a = start_worker(root, cwd.path(), a, &fake("v2", "claim"));
    let mut worker_b = start_worker(root, cwd.path(), b, &fake("v1", "ask"));
    let mut client_a = Client::connect(root, a).await;
    let mut client_b = Client::connect(root, b).await;
    daemon.expect(&format!("live {}", hex(&a.0)));
    daemon.expect(&format!("live {}", hex(&b.0)));

    // The whole chain: agent → MCP server → worker → cockpitd → back.
    client_a.prompt(1).await;
    let said = client_a.coordination(TurnId(1)).await;
    assert!(said.contains("now holds shared"), "{said}");
    // B waits for a decision when everything dies.
    client_b.prompt(1).await;
    let (request_id, fence_epoch) = client_b.asked().await;

    let mut daemon = daemon;
    daemon.process.kill();
    worker_b.kill();
    drop(client_b);

    // A goes on without the daemon; coordination says to retry.
    client_a.prompt(2).await;
    let said = client_a.coordination(TurnId(2)).await;
    assert!(said.contains("unavailable"), "{said}");

    // The daemon comes back: A again, B found dead.
    let daemon = Daemon::start(root);
    daemon.expect(&format!("dead {}", hex(&b.0)));
    daemon.expect(&format!("live {}", hex(&a.0)));
    // It learned again that A holds `shared`.
    let _worker_c = start_worker(root, cwd.path(), c, &fake("v1", "claim"));
    let mut client_c = Client::connect(root, c).await;
    daemon.expect(&format!("live {}", hex(&c.0)));
    client_c.prompt(1).await;
    let said = client_c.coordination(TurnId(1)).await;
    assert!(
        said.contains(&format!("held by session {}", hex(&a.0))),
        "{said}"
    );

    // B's session resumes; the decision asked of the dead worker is stale.
    let _worker_b = start_worker(root, cwd.path(), b, &fake("v1", "ask"));
    let mut client_b = Client::connect(root, b).await;
    let late = client_b
        .ask(WorkerRequest::Resolve {
            request_id,
            fence_epoch,
            by_device: DeviceId([3; 32]),
            decision: Decision::Selected("allow".to_owned()),
        })
        .await;
    assert_eq!(late, Err(WorkerError::Stale));

    client_a.shutdown().await;
    client_b.shutdown().await;
    client_c.shutdown().await;
    drop(daemon);
}
