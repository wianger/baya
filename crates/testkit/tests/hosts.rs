//! Two hosts of one Trust Ring (design §4, §6, P6 acceptance): both
//! daemons in this process on in-memory connections, every worker a real
//! process. A phone passes each host's card to the other; from then on
//! they reach each other themselves. An agent on one host spawns, prompts,
//! waits for and reads a session on the other; a cycle of waits across
//! both hosts is found by probes; the spawn budget holds across hosts.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod ring;
mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cockpitd::daemon::{self, Dialing, Gate, Report, Settings};
use core_ports::{Channel, Duplex as _, Transport as _};
use core_schema::codec;
use core_schema::collab::SessionRef;
use core_schema::control::{Control, Notice, SignedHostCard};
use core_schema::frozen::cert::{AdminCert, DeviceRole};
use core_schema::frozen::crl::Crl;
use core_schema::hex::hex;
use core_schema::ids::{CertId, DeviceId, SessionId, TurnId};
use ipc_local::LocalIpc;
use net_iroh::{Peer, PeerAddr, PeerRole, TrustError, TrustRing, revoke_device};
use ring::{NOW, Ring, public};
use serde_json::{Value, json};
use store_sqlite::{HostTrust, StoreRoot};
use support::{Client, Logs, WAIT, bin, fake, session, start_worker};
use testkit::{MemDuplex, MemPushSink, MemTransport};

/// The daemons of the test, by host: where peers go, and who the host is
/// to them.
type Net = Arc<Mutex<BTreeMap<DeviceId, (daemon::Handle, Peer)>>>;

/// A host's network, in memory: a dial connects to the daemon of that
/// host in this process.
struct MemGate {
    ring: Mutex<TrustRing>,
    me: DeviceId,
    net: Net,
}

impl Gate for MemGate {
    fn merge_crl(&self, crl: &Crl, issuers: &[AdminCert]) -> Result<usize, TrustError> {
        self.ring.lock().unwrap().merge(crl, issuers)
    }

    fn trust(&self) -> TrustRing {
        self.ring.lock().unwrap().clone()
    }

    fn dial(&self, addr: PeerAddr) -> Dialing {
        let net = self.net.lock().unwrap();
        let ends = net.get(&self.me).cloned().zip(net.get(&addr.id).cloned());
        Box::pin(std::future::ready(match ends {
            Some(((mine, me), (theirs, them))) => {
                let (here, there) = MemTransport::pair(me.device, them.device);
                theirs.serve(there, me, false);
                mine.serve(here, them, true);
                Ok(())
            }
            None => Err(format!("no host {} here", hex(&addr.id.0))),
        }))
    }
}

type Reports = tokio::sync::mpsc::UnboundedReceiver<Report>;

/// One host: its ID, where its peers go, its data directory and what it
/// reports.
struct Host {
    id: DeviceId,
    cert: CertId,
    peers: daemon::Handle,
    root: PathBuf,
    reports: Reports,
}

impl Host {
    /// Enrolls a host labelled `label` in `ring` and starts its daemon,
    /// with a repository aliased `web` and the fake agent as `echo` (v2)
    /// and `drive` (v1).
    async fn start(dir: &Path, label: &str, key_seed: u8, ring: &Ring, net: &Net) -> Self {
        let root = dir.join(label);
        std::fs::create_dir_all(&root).unwrap();
        let repo = repo(&dir.join(format!("{label}-repo")));
        let agent = bin("fake-acp-agent");
        let agent = agent.to_str().unwrap();
        std::fs::write(
            root.join("cockpit.toml"),
            format!(
                "[agents.echo]\ncommand = [{agent:?}, \"v2\", \"echo\"]\n\
                 [agents.drive]\ncommand = [{agent:?}, \"v1\", \"drive\"]\n\
                 [repos]\nweb = '{}'\n",
                repo.display()
            ),
        )
        .unwrap();
        let mut trust = HostTrust::open(&StoreRoot::new(&root), || [key_seed; 32]).unwrap();
        let id = DeviceId(public(trust.secret_key().unwrap()));
        let cert = ring.device(DeviceRole::Host, id.0, label).await;
        trust
            .enroll(
                &store_sqlite::Ring {
                    root_key: ring.root.public(),
                    host_cert: cert.encode(),
                    admin_cert: ring.admin.encode(),
                },
                &[(ring.admin.cert_id.0, ring.admin.encode())],
                &Crl::default().encode(),
            )
            .unwrap();
        drop(trust);

        let (reports, seen) = tokio::sync::mpsc::unbounded_channel();
        let daemon = daemon::open(
            LocalIpc,
            MemPushSink::default(),
            Settings {
                root: root.clone(),
                scan_every: Duration::from_millis(200),
                worker: bin("acp-worker"),
            },
            reports,
        )
        .await
        .unwrap();
        assert_eq!(daemon.host(), id);
        let peers = daemon.peers();
        tokio::spawn(daemon.run());
        let me = Peer {
            device: id,
            role: PeerRole::Host,
            admin: ring.admin.cert_id,
            cert: cert.cert_id,
            label: label.to_owned(),
        };
        net.lock().unwrap().insert(id, (peers.clone(), me));
        peers.joined(Arc::new(MemGate {
            ring: Mutex::new(TrustRing::new(ring.root.public()).unwrap()),
            me: id,
            net: net.clone(),
        }));
        peers.online(Vec::new(), Vec::new());
        Self {
            id,
            cert: cert.cert_id,
            peers,
            root,
            reports: seen,
        }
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

    /// The cards `host_trust.db` keeps.
    fn cards(&self) -> Vec<SignedHostCard> {
        HostTrust::open(&StoreRoot::new(&self.root), || unreachable!())
            .unwrap()
            .cards()
            .unwrap()
            .iter()
            .map(|bytes| codec::decode(bytes).unwrap())
            .collect()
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

/// A phone on Ch0 of a host.
async fn phone(host: &Host, ring: &Ring) -> MemDuplex {
    let device = DeviceId(public([41; 32]));
    let (mine, theirs) = MemTransport::pair(device, host.id);
    host.peers.serve(
        mine,
        Peer {
            device,
            role: PeerRole::Client,
            admin: ring.admin.cert_id,
            cert: CertId([41; 16]),
            label: "phone".to_owned(),
        },
        false,
    );
    theirs.open(Channel::Control).await.unwrap()
}

/// The cards a host sends a phone that connects.
async fn cards_from(ch0: &mut MemDuplex) -> Vec<SignedHostCard> {
    loop {
        let frame = tokio::time::timeout(WAIT, ch0.recv())
            .await
            .expect("no cards came")
            .unwrap()
            .unwrap();
        if let Control::Notice(Notice::Cards(cards)) = codec::decode(&frame).unwrap() {
            return cards;
        }
    }
}

/// The phone shows each host the other: from then on they know each
/// other, and keep it.
async fn introduce(a: &Host, b: &Host, ring: &Ring) {
    let mut to_a = phone(a, ring).await;
    let mut to_b = phone(b, ring).await;
    let from_a = cards_from(&mut to_a).await;
    let from_b = cards_from(&mut to_b).await;
    assert_eq!(from_a[0].card.label, "alpha");
    assert_eq!(from_a[0].card.repos, ["web"]);
    to_b.send(codec::encode(&Control::Notice(Notice::Cards(from_a))))
        .await
        .unwrap();
    to_a.send(codec::encode(&Control::Notice(Notice::Cards(from_b))))
        .await
        .unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        let (a_knows, b_knows) = (a.cards(), b.cards());
        if a_knows.iter().any(|c| c.card.host == b.id)
            && b_knows.iter().any(|c| c.card.host == a.id)
        {
            return;
        }
        assert!(Instant::now() < deadline, "the hosts never met");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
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
        self.client.said(TurnId(n.into()), "reply-").await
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
    let dir = tempfile::tempdir().unwrap();
    let ring = Ring::new();
    let net = Net::default();
    let mut a = Host::start(dir.path(), "alpha", 51, &ring, &net).await;
    let b = Host::start(dir.path(), "beta", 52, &ring, &net).await;
    let _logs_a = Logs(a.root.clone());
    let _logs_b = Logs(b.root.clone());
    introduce(&a, &b, &ring).await;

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
        .call("session_list", json!({ "host": hex(&b.id.0) }))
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

    deadlock_across_hosts(&mut root, &a, &b, me).await;
    budget_across_hosts(&mut root, me).await;
    revoked(&mut root, &a, &b, &ring).await;
}

/// The Admin revokes beta: alpha forgets it and reaches it no more.
async fn revoked(root: &mut Driver, a: &Host, b: &Host, ring: &Ring) {
    let mut crl = Crl::default();
    crl.insert(
        revoke_device(&ring.signer, &ring.admin, b.cert, NOW)
            .await
            .unwrap(),
    )
    .unwrap();
    let mut to_a = phone(a, ring).await;
    let notice = Control::Notice(Notice::Crl {
        crl: crl.encode(),
        issuers: vec![ring.admin.encode()],
    });
    to_a.send(codec::encode(&notice)).await.unwrap();
    let deadline = Instant::now() + WAIT;
    while a.cards().iter().any(|c| c.card.host == b.id) {
        assert!(Instant::now() < deadline, "alpha kept beta's card");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let said = root
        .call("session_spawn", spawn_on("beta", "echo", "hello"))
        .await;
    assert!(
        said.contains("no host beta in this host's PeerDirectory"),
        "{said}"
    );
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
        let said = e_client.said(TurnId(turn.into()), "reply-").await;
        if deadlocked.is_none() && said.contains("would deadlock") {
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
    let said = root.client.said(TurnId(r_waits.into()), "reply-").await;
    assert!(said.contains("turn 2 ended"), "{said}");
    let said = root.call("release", json!({ "resource": "res" })).await;
    assert!(said.starts_with("Released res"), "{said}");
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
