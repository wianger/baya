//! Real processes (design §6, P5 acceptance): collied, acp-worker and the
//! fake agent, killed the way a user or the OS kills them (SIGKILL on
//! Linux, `TerminateProcess` — Task Manager's "End task" — on Windows).
//!
//! Needs the binaries: run through `cargo xtask e2e`, which builds them and
//! sets `COLLIE_BIN_DIR`.

mod support;

use core_schema::event::Decision;
use core_schema::hex::hex;
use core_schema::ids::{DeviceId, TurnId};
use core_schema::worker::{WorkerError, WorkerRequest};
use support::{Client, Daemon, Logs, fake, session, start_worker};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn killed_daemons_and_workers_are_found_again() {
    let dir = support::scratch();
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

    // The whole chain: agent → MCP server → worker → collied → back.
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
            by_device: DeviceId::from_static("d3"),
            decision: Decision::Selected("allow".to_owned()),
        })
        .await;
    assert_eq!(late, Err(WorkerError::Stale));

    client_a.shutdown().await;
    client_b.shutdown().await;
    client_c.shutdown().await;
    drop(daemon);
}

/// A wait with a limit ends when it runs out, on a resource and on a
/// topic, and only the wait ends: the holder still holds.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_limited_wait_ends_and_takes_nothing_away() {
    let dir = support::scratch();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let (holder, waiter) = (session(0x11), session(0x12));
    let daemon = Daemon::start(root);
    let _worker_h = start_worker(root, cwd.path(), holder, &fake("v1", "drive"));
    let _worker_w = start_worker(root, cwd.path(), waiter, &fake("v1", "drive"));
    let mut client_h = Client::connect(root, holder).await;
    let mut client_w = Client::connect(root, waiter).await;
    daemon.expect(&format!("live {}", hex(&holder.0)));
    daemon.expect(&format!("live {}", hex(&waiter.0)));
    let said = claim(&mut client_h, 1, "res").await;
    assert!(said.contains("now holds res"), "{said}");

    for (turn, arguments) in [
        (1, serde_json::json!({ "resource": "res", "timeout_s": 1 })),
        (2, serde_json::json!({ "topic": "news", "timeout_s": 1 })),
    ] {
        let asked = std::time::Instant::now();
        let call = serde_json::json!({ "tool": "wait", "arguments": arguments });
        client_w.prompt_text(turn, &call.to_string()).await;
        let said = client_w.said(TurnId(turn.into()), "a:reply-").await;
        assert!(said.contains("the time limit ran out"), "{said}");
        assert!(asked.elapsed() >= std::time::Duration::from_secs(1));
    }
    let said = claim(&mut client_w, 3, "res").await;
    assert!(
        said.contains(&format!("held by session {}", hex(&holder.0))),
        "{said}"
    );

    client_h.shutdown().await;
    client_w.shutdown().await;
    drop(daemon);
}

/// Has a `drive` agent call `claim {resource}` in `turn`; what it was told.
async fn claim(client: &mut Client, turn: u8, resource: &str) -> String {
    let call = serde_json::json!({ "tool": "claim", "arguments": { "resource": resource } });
    client.prompt_text(turn, &call.to_string()).await;
    client.said(TurnId(turn.into()), "a:reply-").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_hung_worker_keeps_its_claims_and_holds_up_nobody() {
    let dir = support::scratch();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let (h, g) = (session(0x1), session(0x2));

    // H holds `shared`, recorded by the first daemon.
    let mut daemon = Daemon::start(root);
    let mut worker_h = start_worker(root, cwd.path(), h, &fake("v2", "claim"));
    let mut client_h = Client::connect(root, h).await;
    daemon.expect(&format!("live {}", hex(&h.0)));
    client_h.prompt(1).await;
    let said = client_h.coordination(TurnId(1)).await;
    assert!(said.contains("now holds shared"), "{said}");
    drop(client_h);

    // The daemon restarts while H hangs, holding its lock.
    daemon.process.kill();
    worker_h.suspend();
    let started = std::time::Instant::now();
    let daemon = Daemon::start(root);
    daemon.expect(&format!("unresponsive {} shared", hex(&h.0)));
    let waited = started.elapsed();
    assert!(
        waited < std::time::Duration::from_secs(15),
        "the barrier took {waited:?}"
    );

    // The rest go on: what H holds stays held, everything else is granted.
    let _worker_g = start_worker(root, cwd.path(), g, &fake("v1", "drive"));
    let mut client_g = Client::connect(root, g).await;
    daemon.expect(&format!("live {}", hex(&g.0)));
    let held_by_h = format!("shared is held by session {}", hex(&h.0));
    let said = claim(&mut client_g, 1, "shared").await;
    assert!(said.contains(&held_by_h), "{said}");
    let said = claim(&mut client_g, 2, "other").await;
    assert!(said.contains("now holds other"), "{said}");

    // H answers again: probed back to health, still holding `shared`.
    worker_h.resume();
    daemon.expect(&format!("live {}", hex(&h.0)));
    let said = claim(&mut client_g, 3, "shared").await;
    assert!(said.contains(&held_by_h), "{said}");

    // H dies at last: `shared` is free.
    worker_h.kill();
    daemon.expect(&format!("dead {}", hex(&h.0)));
    let said = claim(&mut client_g, 4, "shared").await;
    assert!(said.contains("now holds shared"), "{said}");
}

#[test]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
fn with_a_log_file_what_the_daemon_notes_goes_there_too() {
    let dir = support::scratch();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    support::configure(
        root,
        &support::tailnet_toml(&support::endpoint(root, "no-tailscaled")),
    );
    std::fs::write(root.join("host"), "host1\n").unwrap();
    // Where the workers would be is a file: every scan notes it cannot look.
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::write(root.join("run").join("workers"), "").unwrap();
    let log = root.join("collied-file.log");
    let _daemon = support::Process(
        std::process::Command::new(support::bin("collied"))
            .arg("--root")
            .arg(root)
            .arg("--log")
            .arg(&log)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.lines().any(|l| l.contains(" note scanning ")) {
            assert!(text.lines().any(|l| l.ends_with(" host host1")), "{text}");
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no note in the log:\n{text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The IPC endpoint of `session`'s live worker under `root`.
fn endpoint_of(root: &std::path::Path, session: core_schema::ids::SessionId) -> String {
    let found = ipc_local::presence::scan(&root.join("run").join("workers")).unwrap();
    found
        .into_iter()
        .find_map(|f| match f {
            ipc_local::presence::Found::Live { session: s, record } if s == session => {
                Some(record.endpoint)
            }
            _ => None,
        })
        .expect("the worker is live")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_cancelled_wait_leaves_the_queue() {
    use std::io::{BufRead as _, BufReader, Write as _};

    let dir = support::scratch();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let (h, g, k) = (session(0x11), session(0x12), session(0x13));
    let daemon = Daemon::start(root);

    // H holds `shared`.
    let mut worker_h = start_worker(root, cwd.path(), h, &fake("v2", "claim"));
    let mut client_h = Client::connect(root, h).await;
    daemon.expect(&format!("live {}", hex(&h.0)));
    client_h.prompt(1).await;
    let said = client_h.coordination(TurnId(1)).await;
    assert!(said.contains("now holds shared"), "{said}");

    // G's agent waits for it through its MCP server, then cancels the call.
    let _worker_g = start_worker(root, cwd.path(), g, &fake("v1", "drive"));
    let _client_g = Client::connect(root, g).await;
    daemon.expect(&format!("live {}", hex(&g.0)));
    let mut mcp = support::Process(
        std::process::Command::new(support::bin("acp-worker"))
            .args(["mcp", &endpoint_of(root, g)])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = mcp.0.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp.0.stdout.take().unwrap());
    let mut send = |message: serde_json::Value| writeln!(stdin, "{message}").unwrap();
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1" } },
    }));
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.contains("\"id\":1"), "{line}");
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "wait", "arguments": { "resource": "shared" } },
    }));
    // The wait reaches the daemon before it is cancelled.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    send(serde_json::json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": { "requestId": 2, "reason": "the turn was cancelled" },
    }));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // The cancelled wait is gone from the queue, not only unanswered: a
    // new wait of G's for `shared` is not refused as its second.
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "wait", "arguments": { "resource": "shared" } },
    }));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // H dies: `shared` is free, and goes to G's new wait, not to the
    // cancelled one.
    worker_h.kill();
    daemon.expect(&format!("dead {}", hex(&h.0)));
    line.clear();
    stdout.read_line(&mut line).unwrap();
    assert!(
        line.contains("\"id\":3") && line.contains("now holds shared"),
        "{line}"
    );
    let _worker_k = start_worker(root, cwd.path(), k, &fake("v1", "drive"));
    let mut client_k = Client::connect(root, k).await;
    daemon.expect(&format!("live {}", hex(&k.0)));
    let said = claim(&mut client_k, 1, "shared").await;
    assert!(!said.contains("now holds shared"), "{said}");

    // A listen no one ends is out when the agent closes stdin: the server
    // ends all the same.
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": { "name": "wait", "arguments": { "topic": "never" } },
    }));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    drop(send);
    drop(stdin);
    let closed = std::time::Instant::now();
    while mcp.0.try_wait().unwrap().is_none() {
        assert!(
            closed.elapsed() < std::time::Duration::from_secs(5),
            "the server outlived its stdin"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A session log another build wrote stops collied before any store is
/// opened, with its own exit code and why left behind; once the log is
/// deleted, collied runs and clears it.
#[test]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
fn a_store_another_build_wrote_stops_collied_and_says_why() {
    use collie_config::status::{STALE_EXIT, Stopped, Why};
    use store_sqlite::{SqliteEventStore, StoreRoot};

    let dir = support::scratch();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    support::configure(
        root,
        &support::tailnet_toml(&support::endpoint(root, "no-tailscaled")),
    );
    std::fs::write(root.join("host"), "host1\n").unwrap();
    let store = StoreRoot::new(root);
    let old = core_schema::ids::SessionId([0x0d; 16]);
    drop(SqliteEventStore::create(&store, &testkit::contract::origin(old)).unwrap());
    rusqlite::Connection::open(store.session_path(old))
        .unwrap()
        .execute("UPDATE info SET events_hash = zeroblob(32)", [])
        .unwrap();

    let log = root.join("collied-file.log");
    let ran = std::process::Command::new(support::bin("collied"))
        .arg("--root")
        .arg(root)
        .arg("--log")
        .arg(&log)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(ran.code(), Some(i32::from(STALE_EXIT)));
    let run = root.join("run");
    let stopped = Stopped::read(&run).unwrap().expect("why it stopped");
    assert_eq!(stopped.why, Why::StaleStores { stores: 1 });
    assert_eq!(stopped.version, env!("CARGO_PKG_VERSION"));
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.contains("stopped: a session log was written by another build"),
        "{text}"
    );

    store.remove_session(old).unwrap();
    let daemon = Daemon::start(root);
    daemon.line("host ");
    assert_eq!(Stopped::read(&run).unwrap(), None);
}
