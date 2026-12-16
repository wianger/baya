//! Two hosts of one Tailnet (design §4, §6, P6 acceptance): both daemons
//! in this process on in-memory links, every worker a real process. Each
//! host learns the other from its roster and dials it when an agent needs
//! it. An agent on one host spawns, prompts, waits for and reads a session
//! on the other, naming its repository; a cycle of waits across both hosts
//! is found by probes; the spawn budget holds across hosts; a host that
//! leaves the Tailnet is no longer reached.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use collied::daemon::{self, Dialing, Net, Report, Settings};
use core_schema::collab::SessionRef;
use core_schema::control::{KnownPeer, PeerRole};
use core_schema::ids::{DeviceId, SessionId, TurnId};
use ipc_local::LocalIpc;
use serde_json::{Value, json};
use support::{Client, Logs, WAIT, bin, fake, session, start_worker};
use testkit::MemTransport;

/// The daemons of the test, by host: where peers go, and who the host is
/// to them.
type Hosts = Arc<Mutex<BTreeMap<DeviceId, (daemon::Handle, KnownPeer)>>>;

/// A host's network, in memory: a dial links to the daemon of that host in
/// this process.
struct MemNet {
    me: DeviceId,
    hosts: Hosts,
}

impl Net for MemNet {
    fn dial(&self, host: DeviceId) -> Dialing {
        let hosts = self.hosts.lock().unwrap();
        let ends = hosts.get(&self.me).cloned().zip(hosts.get(&host).cloned());
        Box::pin(std::future::ready(match ends {
            Some(((mine, me), (theirs, them))) => {
                let (here, there) =
                    MemTransport::pair(me.id, them.id, core_schema::net::LinkKind::HostHost);
                theirs.serve(there, me);
                mine.serve(here, them);
                Ok(())
            }
            None => Err(format!("no host {host} here")),
        }))
    }
}

type Reports = tokio::sync::mpsc::UnboundedReceiver<Report>;

/// One host: its ID, where its peers go, its data directory and what it
/// reports.
struct Host {
    id: DeviceId,
    peers: daemon::Handle,
    root: PathBuf,
    reports: Reports,
}

impl Host {
    /// Starts the daemon of host `label` (its ID `n<label>`), with a
    /// repository aliased `web` and the fake agent as `echo` (v2) and
    /// `drive` (v1).
    async fn start(dir: &Path, label: &str, hosts: &Hosts) -> Self {
        let root = dir.join(label);
        std::fs::create_dir_all(&root).unwrap();
        let repo = repo(&dir.join(format!("{label}-repo")));
        let agent = bin("fake-acp-agent");
        let agent = agent.to_str().unwrap();
        std::fs::write(
            root.join("collie.toml"),
            format!(
                "[agents.echo]\ncommand = [{agent:?}, \"v2\", \"echo\"]\n\
                 [agents.drive]\ncommand = [{agent:?}, \"v1\", \"drive\"]\n\
                 [repos]\nweb = '{}'\n",
                repo.display()
            ),
        )
        .unwrap();
        let id = DeviceId::new(&format!("n{label}")).unwrap();
        let (reports, seen) = tokio::sync::mpsc::unbounded_channel();
        let daemon = daemon::open(
            LocalIpc,
            Settings {
                host: id,
                root: root.clone(),
                scan_every: Duration::from_millis(200),
                worker: bin("acp-worker"),
                launch_timeout: daemon::LAUNCH_TIMEOUT,
            },
            reports,
        )
        .await
        .unwrap();
        let peers = daemon.peers();
        tokio::spawn(daemon.run());
        let me = KnownPeer {
            id,
            label: label.to_owned(),
            addrs: Vec::new(),
            role: PeerRole::Host,
        };
        hosts.lock().unwrap().insert(id, (peers.clone(), me));
        peers.joined(
            label.to_owned(),
            Arc::new(MemNet {
                me: id,
                hosts: hosts.clone(),
            }),
        );
        Self {
            id,
            peers,
            root,
            reports: seen,
        }
    }

    /// The Tailnet as this host sees it: `others` are there.
    fn sees(&self, hosts: &Hosts, others: &[&Host]) {
        let hosts = hosts.lock().unwrap();
        self.peers.roster(
            others.iter().map(|h| hosts[&h.id].1.clone()).collect(),
            BTreeMap::new(),
        );
    }

    async fn live(&mut self, session: SessionId) {
        loop {
            let report = tokio::time::timeout(WAIT, self.reports.recv())
                .await
                .expect("the daemon went quiet")
                .unwrap();
            if report == Report::Live(session) {
                return;
            }
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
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
}

/// A repository with one commit.
fn repo(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "one"]);
    dir.to_owned()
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
        let n = self.start(tool, &arguments).await;
        self.client.said(TurnId(n.into()), "a:reply-").await
    }

    /// Has the agent call `tool` without waiting: the turn it runs in.
    async fn start(&mut self, tool: &str, arguments: &Value) -> u8 {
        self.turn += 1;
        let n = u8::try_from(self.turn).unwrap();
        self.client.prompt_text(n, &call(tool, arguments)).await;
        n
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

/// A spawn on `host`, in a worktree of its `web`.
fn spawn_on(host: &str, agent: &str, prompt: &str) -> Value {
    json!({
        "agent": agent,
        "prompt": prompt,
        "workspace": "worktree",
        "repo": "web",
        "target_host": host,
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn two_hosts_work_together() {
    let dir = support::scratch();
    let hosts = Hosts::default();
    let mut a = Host::start(dir.path(), "alpha", &hosts).await;
    let b = Host::start(dir.path(), "beta", &hosts).await;
    let _logs_a = Logs(a.root.clone());
    let _logs_b = Logs(b.root.clone());
    a.sees(&hosts, &[&b]);
    b.sees(&hosts, &[&a]);

    // The root session works on alpha.
    let cwd = tempfile::tempdir().unwrap();
    let r = session(1);
    let _worker_r = start_worker(&a.root, cwd.path(), r, &fake("v1", "drive"));
    let mut root = Driver {
        client: Client::connect(&a.root, r).await,
        turn: 0,
    };
    a.live(r).await;
    let me = SessionRef {
        host: a.id,
        session: r,
    };

    // Spawn on beta by label, then send, wait and read there.
    let said = root
        .call("session_spawn", spawn_on("beta", "echo", "hello"))
        .await;
    let child = started(&said);
    assert_eq!(child.host, b.id, "{said}");
    let c = json!({ "session": child.text() });
    let said = root.call("session_wait", c.clone()).await;
    assert!(said.contains("turn 1 ended (EndTurn)"), "{said}");
    let read = json!({ "session": child.text(), "view": "final_reply" });
    assert_eq!(root.call("session_read", read.clone()).await, "echo: hello");
    let said = root
        .call(
            "session_send",
            json!({ "session": child.text(), "prompt": "again" }),
        )
        .await;
    assert!(said.contains("started turn 2"), "{said}");
    let said = root.call("session_wait", c).await;
    assert!(said.contains("turn 2 ended"), "{said}");
    assert_eq!(root.call("session_read", read).await, "echo: again");
    let said = root
        .call("session_list", json!({ "host": b.id.to_string() }))
        .await;
    assert!(
        said.contains(&format!(
            "{} echo (live, idle, child of {})",
            child.text(),
            me.text()
        )),
        "{said}"
    );
    // A session of another host works in one of that host's repositories.
    let said = root
        .call(
            "session_spawn",
            json!({ "agent": "echo", "prompt": "x", "workspace": "direct", "target_host": "beta" }),
        )
        .await;
    assert!(
        said.contains("worktree of one of this host's repositories"),
        "{said}"
    );

    // A repository beta never announced is refused here, before any call.
    let said = root
        .call(
            "session_spawn",
            json!({ "agent": "echo", "prompt": "x", "workspace": "worktree",
                    "repo": "nope", "target_host": "beta" }),
        )
        .await;
    assert!(
        said.contains("no repository nope on host beta: its aliases are web"),
        "{said}"
    );

    // An explicit base beta's repository lacks fails at once: nothing is
    // fetched to find it.
    let asked = Instant::now();
    let said = root
        .call(
            "session_spawn",
            json!({ "agent": "echo", "prompt": "x", "workspace": "worktree",
                    "repo": "web", "base": "no-such-rev", "target_host": "beta" }),
        )
        .await;
    assert!(
        said.contains("could not start") && said.contains("no-such-rev"),
        "{said}"
    );
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );

    deadlock_across_hosts(&mut root, &a, &b, me).await;
    budget_across_hosts(&mut root, me).await;
    a_late_answer_misses_the_next_worker(&mut root, &mut a, &b).await;
    left(&mut root, &a, &hosts).await;
}

/// Beta leaves the Tailnet: alpha reaches it no more.
async fn left(root: &mut Driver, a: &Host, hosts: &Hosts) {
    a.sees(hosts, &[]);
    let deadline = Instant::now() + WAIT;
    loop {
        let said = root
            .call("session_spawn", spawn_on("beta", "echo", "hello"))
            .await;
        if said.contains("no Collie host beta in the Tailnet") {
            return;
        }
        assert!(Instant::now() < deadline, "{said}");
    }
}

/// The root R holds `res` and waits for D on beta; D waits for E, which
/// D spawned back on alpha; E's claim of `res` could never succeed. Only
/// probes through both hosts can tell.
async fn deadlock_across_hosts(root: &mut Driver, a: &Host, b: &Host, me: SessionRef) {
    let spawn_e = call(
        "session_spawn",
        &spawn_on("alpha", "drive", &call("session_list", &json!({}))),
    );
    let said = root
        .call("session_spawn", spawn_on("beta", "drive", &spawn_e))
        .await;
    let d = started(&said);
    let said = root
        .call("session_wait", json!({ "session": d.text() }))
        .await;
    assert!(said.contains("turn 1 ended"), "{said}");
    // A wait with a limit, served by beta, ends there when it runs out.
    let said = root
        .call(
            "session_wait",
            json!({ "session": d.text(), "turn": 50, "timeout_s": 1 }),
        )
        .await;
    assert!(said.contains("the time limit ran out"), "{said}");
    let e = started(
        &root
            .call(
                "session_read",
                json!({ "session": d.text(), "view": "final_reply" }),
            )
            .await,
    );
    assert_eq!(e.host, a.id);
    let said = root.call("claim", json!({ "resource": "res" })).await;
    assert!(said.contains("now holds res"), "{said}");

    // R waits for D's next turn, in which D waits for E's turn 6.
    let r_waits = root
        .start("session_wait", &json!({ "session": d.text(), "turn": 2 }))
        .await;
    let mut d_client = Client::connect(&b.root, d.session).await;
    d_client
        .prompt_text(
            2,
            &call("session_wait", &json!({ "session": e.text(), "turn": 6 })),
        )
        .await;
    let mut e_client = Client::connect(&a.root, e.session).await;
    let claim = call("claim", &json!({ "resource": "res" }));
    let mut deadlocked = None;
    for turn in 2..=6_u8 {
        let asked = Instant::now();
        e_client.prompt_text(turn, &claim).await;
        let said = e_client.said(TurnId(turn.into()), "a:reply-").await;
        if deadlocked.is_none() && said.contains("would wait for each other forever") {
            deadlocked = Some((said, asked.elapsed()));
        }
    }
    let (said, took) = deadlocked.expect("E's claim never came back as a deadlock");
    assert!(
        said.contains(&format!(
            "{} → {} → {} → {}",
            e.text(),
            me.text(),
            d.text(),
            e.text()
        )),
        "{said}"
    );
    assert!(took < daemon::PROBE_HOP, "the probes took {took:?}");
    // E's turn 6 ended: D's wait, D's turn 2 and with them R's wait end.
    let said = root.client.said(TurnId(r_waits.into()), "a:reply-").await;
    assert!(said.contains("turn 2 ended"), "{said}");
    let said = root.call("release", json!({ "resource": "res" })).await;
    assert!(said.starts_with("Released res"), "{said}");

    // R and D, on two hosts, start waiting for each other at once: each
    // wait, while its probes run, is in the other's way, so at least one
    // is told; the other ends with it.
    let r_turn = root
        .start("session_wait", &json!({ "session": d.text(), "turn": 3 }))
        .await;
    d_client
        .prompt_text(
            3,
            &call(
                "session_wait",
                &json!({ "session": me.text(), "turn": r_turn }),
            ),
        )
        .await;
    let r_said = root.client.said(TurnId(r_turn.into()), "a:reply-").await;
    let d_said = d_client.said(TurnId(3), "a:reply-").await;
    let forever = "would wait for each other forever";
    assert!(
        r_said.contains(forever) || d_said.contains(forever),
        "R: {r_said}\nD: {d_said}"
    );
}

/// A session's worker waits on beta and is replaced before the answer
/// comes: its successor numbers requests from the start again, and its
/// own wait on beta is not completed by the answer meant for the first.
async fn a_late_answer_misses_the_next_worker(root: &mut Driver, alpha: &mut Host, beta: &Host) {
    let mut children = Vec::new();
    for _ in 0..2 {
        let child = started(
            &root
                .call("session_spawn", spawn_on("beta", "echo", "one"))
                .await,
        );
        let said = root
            .call("session_wait", json!({ "session": child.text() }))
            .await;
        assert!(said.contains("turn 1 ended"), "{said}");
        children.push(child);
    }
    let (one, two) = (children[0], children[1]);
    // A waiter on alpha: its first prompt, so its worker's first request, is a
    // wait on beta for the first child's turn 2.
    let waiter = started(
        &root
            .call(
                "session_spawn",
                spawn_on(
                    "alpha",
                    "drive",
                    &call("session_wait", &json!({ "session": one.text(), "turn": 2 })),
                ),
            )
            .await,
    );
    alpha.live(waiter.session).await;
    let workers = alpha.root.join("run").join("workers");
    let pid = loop {
        if let Ok(ipc_local::presence::Found::Live { record, .. }) =
            ipc_local::presence::probe(&workers, waiter.session)
        {
            break record.pid;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    kill(pid);
    while !matches!(
        ipc_local::presence::probe(&workers, waiter.session),
        Ok(ipc_local::presence::Found::Dead { .. })
    ) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let cwd = tempfile::tempdir().unwrap();
    let _worker = start_worker(
        &alpha.root,
        cwd.path(),
        waiter.session,
        &fake("v1", "drive"),
    );
    let mut next = Driver {
        client: Client::connect(&alpha.root, waiter.session).await,
        turn: 1,
    };
    alpha.live(waiter.session).await;
    // The first request of the next: a wait on beta for the second child's turn 2.
    let waits = next
        .start("session_wait", &json!({ "session": two.text(), "turn": 2 }))
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut c_client = Client::connect(&beta.root, one.session).await;
    c_client.prompt_text(2, "two").await;
    c_client.said(TurnId(2), "echo-").await;
    let early = tokio::time::timeout(
        Duration::from_secs(2),
        next.client.said(TurnId(waits.into()), "a:reply-"),
    )
    .await;
    assert!(
        early.is_err(),
        "the first child's answer reached the next worker: {early:?}"
    );
    let mut d_client = Client::connect(&beta.root, two.session).await;
    d_client.prompt_text(2, "two").await;
    let said = next.client.said(TurnId(waits.into()), "a:reply-").await;
    assert!(said.contains("turn 2 ended"), "{said}");
}

/// Kills process `pid` at once.
fn kill(pid: u32) {
    let status = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .status()
    } else {
        Command::new("kill").args(["-9", &pid.to_string()]).status()
    };
    assert!(status.unwrap().success());
}

/// Each level spawns the next on the other host: the fourth is refused.
async fn budget_across_hosts(root: &mut Driver, me: SessionRef) {
    let leaf = call("session_spawn", &spawn_on("alpha", "echo", "too deep"));
    let third = call("session_spawn", &spawn_on("beta", "drive", &leaf));
    let second = call("session_spawn", &spawn_on("alpha", "drive", &third));
    let said = root
        .call("session_spawn", spawn_on("beta", "drive", &second))
        .await;
    let mut chain = vec![me, started(&said)];
    while chain.len() < 4 {
        let last = *chain.last().unwrap();
        let said = root
            .call("session_wait", json!({ "session": last.text(), "turn": 1 }))
            .await;
        assert!(said.contains("turn 1 ended"), "{said}");
        let reply = root
            .call(
                "session_read",
                json!({ "session": last.text(), "view": "final_reply" }),
            )
            .await;
        chain.push(started(&reply));
    }
    assert_ne!(chain[2].host, chain[3].host);
    let deepest = chain[3];
    let said = root
        .call(
            "session_wait",
            json!({ "session": deepest.text(), "turn": 1 }),
        )
        .await;
    assert!(said.contains("turn 1 ended"), "{said}");
    let reply = root
        .call(
            "session_read",
            json!({ "session": deepest.text(), "view": "final_reply" }),
        )
        .await;
    assert!(reply.contains("the spawn budget is used up"), "{reply}");
}
