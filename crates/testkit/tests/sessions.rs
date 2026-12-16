//! Sessions working with sessions through real processes (design §6, P6
//! acceptance): a driving agent calls the Coordination MCP's session
//! primitives, collied launches and arbitrates, children run the fake
//! agent.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::path::Path;
use std::process::Command;

use core_schema::collab::SessionRef;
use core_schema::ids::{SessionId, TurnId};
use serde_json::{Value, json};
use support::{Client, Daemon, Logs, bin, fake, session, start_worker};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// A repository with a commit and work in progress on top: a changed
/// file, a staged one and an untracked one.
fn repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    std::fs::write(repo.join("b.txt"), "b\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    std::fs::write(repo.join("b.txt"), "b staged\n").unwrap();
    git(&repo, &["add", "b.txt"]);
    std::fs::write(repo.join("a.txt"), "one\nwip\n").unwrap();
    std::fs::write(repo.join("new.txt"), "untracked\n").unwrap();
    repo
}

/// The parent's working state, everything a snapshot must leave alone.
fn state(repo: &Path) -> (String, String, Vec<u8>) {
    (
        git(repo, &["status", "--porcelain=v2", "--untracked-files=all"]),
        git(repo, &["for-each-ref"]),
        std::fs::read(repo.join(".git").join("index")).unwrap(),
    )
}

/// `collie.toml` with the fake agent as `echo` (v2) and `drive` (v1).
fn configure(root: &Path) {
    let agent = bin("fake-acp-agent");
    let agent = agent.to_str().unwrap();
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        root.join("collie.toml"),
        format!(
            "[agents.echo]\ncommand = [{agent:?}, \"v2\", \"echo\"]\n\
             [agents.drive]\ncommand = [{agent:?}, \"v1\", \"drive\"]\n"
        ),
    )
    .unwrap();
}

/// A tool call for a driving agent.
fn call(tool: &str, arguments: &Value) -> String {
    json!({ "tool": tool, "arguments": arguments }).to_string()
}

/// A driving agent's session and the next turn it will run.
struct Driver {
    client: Client,
    turn: u32,
}

impl Driver {
    /// Has the agent call `tool`; what it was told.
    async fn call(&mut self, tool: &str, arguments: Value) -> String {
        self.turn += 1;
        let n = u8::try_from(self.turn).unwrap();
        self.client.prompt_text(n, &call(tool, &arguments)).await;
        self.client.said(TurnId(self.turn), "a:reply-").await
    }
}

/// The session named in `Started session <ref> on turn …`.
fn started(said: &str) -> SessionRef {
    let name = said
        .strip_prefix("Started session ")
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("not a spawn: {said}"));
    SessionRef::parse(name).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn sessions_spawn_send_wait_read_and_deadlock() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure(&root);
    let _logs = Logs(root.clone());
    let repo = repo(dir.path());
    let daemon = Daemon::start(&root);
    let host = daemon.line("host ");

    let r = session(1);
    let _worker_r = start_worker(&root, &repo, r, &fake("v1", "drive"));
    let mut driver = Driver {
        client: Client::connect(&root, r).await,
        turn: 0,
    };
    daemon.expect(&format!("live {}", core_schema::hex::hex(&r.0)));
    let me = SessionRef::parse(&format!("{host}:{}", core_schema::hex::hex(&r.0))).unwrap();

    // A snapshot of the parent's work in progress; the parent untouched.
    let before = state(&repo);
    let said = driver
        .call(
            "session_spawn",
            json!({ "agent": "echo", "prompt": "hello", "workspace": "snapshot" }),
        )
        .await;
    let child = started(&said);
    assert!(said.ends_with("on turn 1."), "{said}");
    assert_eq!(state(&repo), before, "the snapshot touched the parent");
    let snap = root
        .join("workspaces")
        .join("snapshots")
        .join(core_schema::hex::hex(&child.session.0));
    assert_eq!(
        std::fs::read_to_string(snap.join("a.txt")).unwrap(),
        "one\nwip\n"
    );
    assert_eq!(
        std::fs::read_to_string(snap.join("b.txt")).unwrap(),
        "b staged\n"
    );
    assert!(snap.join("new.txt").exists());

    // Wait, read, send, again.
    let c = json!({ "session": child.text() });
    let said = driver.call("session_wait", c.clone()).await;
    assert!(said.contains("turn 1 ended (EndTurn)"), "{said}");
    let read = |view: &str| json!({ "session": child.text(), "view": view });
    assert_eq!(
        driver.call("session_read", read("final_reply")).await,
        "echo: hello"
    );
    let said = driver
        .call(
            "session_send",
            json!({ "session": child.text(), "prompt": "again" }),
        )
        .await;
    assert!(said.contains("started turn 2"), "{said}");
    let said = driver.call("session_wait", c.clone()).await;
    assert!(said.contains("turn 2 ended"), "{said}");
    assert_eq!(
        driver.call("session_read", read("final_reply")).await,
        "echo: again"
    );
    let said = driver.call("session_read", read("diff")).await;
    assert!(said.starts_with("No changes since"), "{said}");
    let said = driver
        .call(
            "session_read",
            json!({ "session": child.text(), "view": "events", "last": 50 }),
        )
        .await;
    assert!(said.contains("turn 2 ended"), "{said}");
    let said = driver.call("session_list", json!({})).await;
    assert!(
        said.contains(&format!(
            "{} echo (live, idle, child of {})",
            child.text(),
            me.text()
        )),
        "{said}"
    );
    assert!(
        said.contains(&format!("{} e2e (live, running turn", me.text())),
        "{said}"
    );
    let said = driver.call("session_cancel", c.clone()).await;
    assert!(said.starts_with("Cancelled"), "{said}");
    assert_eq!(state(&repo), before, "the child touched the parent");

    // Another root's session is out of reach.
    let other = session(2);
    let _worker_o = start_worker(&root, &repo, other, &fake("v2", "echo"));
    daemon.expect(&format!("live {}", core_schema::hex::hex(&other.0)));
    let outsider = format!("{host}:{}", core_schema::hex::hex(&other.0));
    let said = driver
        .call(
            "session_read",
            json!({ "session": outsider, "view": "final_reply" }),
        )
        .await;
    assert!(said.contains("in your collaboration tree"), "{said}");

    mixed_deadlock(&mut driver, &root, r, me).await;
}

/// R holds `res` and waits for D; D claiming `res` could never succeed.
async fn mixed_deadlock(driver: &mut Driver, root: &Path, r: SessionId, me: SessionRef) {
    let said = driver
        .call(
            "session_spawn",
            json!({
                "agent": "drive",
                "prompt": call("session_list", &json!({})),
                "workspace": "direct",
            }),
        )
        .await;
    let d = started(&said);
    let said = driver
        .call("session_wait", json!({ "session": d.text() }))
        .await;
    assert!(said.contains("turn 1 ended"), "{said}");
    // A claim the host cannot record is refused, and is not held: the
    // host's index is locked by another writer meanwhile.
    let index_path = store_sqlite::StoreRoot::new(root).index_path();
    let blocker = rusqlite::Connection::open(&index_path).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let said = driver.call("claim", json!({ "resource": "res" })).await;
    assert!(
        said.contains("Refused: the host could not record it"),
        "{said}"
    );
    blocker.execute_batch("ROLLBACK").unwrap();
    drop(blocker);
    let said = driver.call("claim", json!({ "resource": "res" })).await;
    assert!(said.contains("now holds res"), "{said}");
    // Recorded: a host starting again finds it held.
    let index = store_sqlite::SqliteIndexStore::open(&store_sqlite::StoreRoot::new(root)).unwrap();
    let claims = core_ports::IndexStore::claims(&index).await.unwrap();
    assert_eq!(claims, [("res".to_owned(), r)]);
    drop(index);
    // R's next turn waits for D's turn 6.
    driver.turn += 1;
    let waiting = driver.turn;
    driver
        .client
        .prompt_text(
            u8::try_from(waiting).unwrap(),
            &call("session_wait", &json!({ "session": d.text(), "turn": 6 })),
        )
        .await;
    let mut d_client = Client::connect(root, d.session).await;
    // D waits for a turn of R's long over: told so, never a cycle with R's
    // wait for D.
    let over = call("session_wait", &json!({ "session": me.text(), "turn": 1 }));
    d_client.prompt_text(2, &over).await;
    let said = d_client.said(TurnId(2), "a:reply-").await;
    assert!(said.contains("turn 1 ended"), "{said}");
    let claim = call("claim", &json!({ "resource": "res" }));
    let mut deadlocked = None;
    for turn in 3..=6_u8 {
        d_client.prompt_text(turn, &claim).await;
        let said = d_client.said(TurnId(turn.into()), "a:reply-").await;
        if deadlocked.is_none() && said.contains("would wait for each other forever") {
            deadlocked = Some(said);
        }
    }
    let said = deadlocked.expect("D's claim never came back as a deadlock");
    assert!(
        said.contains(&format!("{} → {} → {}", d.text(), me.text(), d.text())),
        "{said}"
    );
    // D's turn 6 ended: R's wait is over, and with it the cycle.
    let said = driver.client.said(TurnId(waiting), "a:reply-").await;
    assert!(said.contains("turn 6 ended"), "{said}");
    d_client.prompt_text(7, &claim).await;
    let said = d_client.said(TurnId(7), "a:reply-").await;
    assert!(
        said.contains(&format!(
            "res is held by session {}",
            core_schema::hex::hex(&r.0)
        )),
        "{said}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_spawn_chain_stops_at_the_budget() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure(&root);
    let _logs = Logs(root.clone());
    let cwd = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(&root);
    let host = daemon.line("host ");

    let r = session(3);
    let _worker_r = start_worker(&root, cwd.path(), r, &fake("v1", "drive"));
    let mut driver = Driver {
        client: Client::connect(&root, r).await,
        turn: 0,
    };
    daemon.expect(&format!("live {}", core_schema::hex::hex(&r.0)));

    // Each child's first prompt spawns the next: the fourth level is one
    // too many.
    let spawn = |prompt: String| {
        call(
            "session_spawn",
            &json!({ "agent": "drive", "prompt": prompt, "workspace": "direct" }),
        )
    };
    let leaf = call(
        "session_spawn",
        &json!({ "agent": "echo", "prompt": "too deep", "workspace": "direct" }),
    );
    let said = driver
        .call(
            "session_spawn",
            json!({ "agent": "drive", "prompt": spawn(spawn(leaf)), "workspace": "direct" }),
        )
        .await;
    let mut chain = vec![
        SessionRef::parse(&format!("{host}:{}", core_schema::hex::hex(&r.0))).unwrap(),
        started(&said),
    ];
    // Down the chain: each level's first reply names the next.
    while chain.len() < 4 {
        let last = *chain.last().unwrap();
        let said = driver
            .call("session_wait", json!({ "session": last.text(), "turn": 1 }))
            .await;
        assert!(said.contains("turn 1 ended"), "{said}");
        let reply = driver
            .call(
                "session_read",
                json!({ "session": last.text(), "view": "final_reply" }),
            )
            .await;
        chain.push(started(&reply));
    }
    let deepest = chain[3];
    let said = driver
        .call(
            "session_wait",
            json!({ "session": deepest.text(), "turn": 1 }),
        )
        .await;
    assert!(said.contains("turn 1 ended"), "{said}");
    let reply = driver
        .call(
            "session_read",
            json!({ "session": deepest.text(), "view": "final_reply" }),
        )
        .await;
    assert!(reply.contains("the spawn budget is used up"), "{reply}");
    let list = driver.call("session_list", json!({})).await;
    assert_eq!(list.lines().count(), 4, "{list}");
}
