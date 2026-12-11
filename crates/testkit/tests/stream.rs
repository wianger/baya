//! The streaming benchmark (polish Phase B): one long reply, from the
//! agent to the phone's open session, through everything in between: the
//! fake agent and a real worker as processes, collied and the phone's
//! engine in this process, linked in memory.
//!
//! The agent thinks, then replies, each in `COLLIE_BENCH_CHUNKS` chunks of
//! a word (4000), `COLLIE_BENCH_PACE` chunks a second (as fast as it can
//! when unset). `COLLIE_BENCH_FOLLOW=0` leaves the session unopened on the
//! phone, so the two runs set the host's share apart from the phone's. Printed per protocol: the wall time from the prompt to
//! the phone showing the whole reply, ended; the CPU time of the worker,
//! and of this process (collied, the engine and the harness); and how many
//! views the engine sent the app.
//!
//! Linux only (it reads `/proc`). Run through `cargo xtask bench`, which
//! builds everything optimised.

#![cfg(target_os = "linux")]

mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use collied::daemon::Handle;
use core_reducer::{TimelineItem, TurnStatus};
use core_schema::control::{NewSession, Place, Reply, SessionCommand};
use core_schema::event::BlockContent;
use core_schema::ids::{DeviceId, PromptId, SessionId, TurnId};
use ipc_local::presence::{self, Found};
use mobile_ffi::engine::{Ask, DialFailure, Dialer, Engine, OpenSession, Phase, Update};
use store_sqlite::{Mirror, PhoneHosts};
use support::phone::{Phone, start_daemon};
use support::{Logs, text, workers_dir};
use testkit::MemTransport;
use tokio::sync::mpsc;

/// Chunks of thinking, and as many of the reply.
fn chunks() -> u32 {
    std::env::var("COLLIE_BENCH_CHUNKS").map_or(4000, |n| n.parse().expect("a number of chunks"))
}

/// Whether the phone opens the session and follows it: unset or `1`. With
/// `0` it only sees the session's row, which sets the host's share apart.
fn follow() -> bool {
    std::env::var("COLLIE_BENCH_FOLLOW").map_or(true, |f| f != "0")
}

/// Chunks a second, if paced.
fn pace() -> Option<u32> {
    std::env::var("COLLIE_BENCH_PACE")
        .ok()
        .map(|n| n.parse().expect("chunks a second"))
}
/// How long the whole run may take.
const LIMIT: Duration = Duration::from_secs(300);

struct MemDialer {
    host: DeviceId,
    peers: Handle,
}

impl Dialer for MemDialer {
    type Link = MemTransport;

    fn dial(
        &self,
        _address: &str,
    ) -> impl Future<Output = Result<MemTransport, DialFailure>> + Send {
        let me = Phone::known(1);
        let (mine, theirs) = MemTransport::pair(self.host, me.id);
        self.peers.serve(mine, me);
        std::future::ready(Ok(theirs))
    }
}

fn configure(root: &Path) {
    let agent = support::bin("fake-acp-agent");
    let agent = agent.to_str().unwrap();
    std::fs::create_dir_all(root).unwrap();
    let chunks = chunks();
    let pace = pace().map_or(String::new(), |p| format!(", \"{p}\""));
    std::fs::write(
        root.join("collie.toml"),
        format!(
            "[agents.v1]\ncommand = [{agent:?}, \"v1\", \"stream\", \"{chunks}\"{pace}]\n\
             [agents.v2]\ncommand = [{agent:?}, \"v2\", \"stream\", \"{chunks}\"{pace}]\n"
        ),
    )
    .unwrap();
}

/// CPU time `pid` has used, user and system.
fn cpu(pid: &str) -> Duration {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // The fields after the command, which is in parentheses.
    let fields: Vec<&str> = stat[stat.rfind(')').unwrap() + 2..].split(' ').collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    // USER_HZ is 100 on every Linux this runs on.
    Duration::from_millis(ticks * 10)
}

/// CPU time of each thread of `pid`, by name, most first.
fn threads(pid: &str) -> Vec<(String, Duration)> {
    let mut by_name = std::collections::BTreeMap::<String, Duration>::new();
    for task in std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .flatten()
    {
        let tid = task.file_name().to_string_lossy().into_owned();
        let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        *by_name.entry(name.trim().to_owned()).or_default() += cpu(&format!("{pid}/task/{tid}"));
    }
    let mut all: Vec<_> = by_name.into_iter().collect();
    all.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
    all
}

/// The text of the reply the phone shows.
fn reply(open: &OpenSession) -> usize {
    open.view
        .timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Message(m) if m.id.0 == "reply" => Some(m),
            _ => None,
        })
        .flat_map(|m| &m.blocks)
        .map(|b| match &b.content {
            BlockContent::Text(t) => t.len(),
            _ => 0,
        })
        .sum()
}

/// The length of the reply the agent says.
fn expected() -> usize {
    let words = [
        "the ", "worker ", "folds ", "each ", "chunk ", "into ", "a\n", "`block` ",
    ];
    (0..chunks() as usize)
        .map(|i| words[i % words.len()].len())
        .sum()
}

/// Updates until the open `session` is live, idle after a turn, and shows
/// `chars` of the reply; how many views of it came meanwhile.
async fn shown(
    updates: &mut mpsc::UnboundedReceiver<Update>,
    session: SessionId,
    chars: usize,
) -> u32 {
    let mut views = 0;
    loop {
        match updates.recv().await.expect("the engine stopped") {
            Update::Session(open) if open.session == session => {
                views += 1;
                if open.phase == Phase::Live
                    && matches!(open.view.turn, TurnStatus::Idle { last: Some(_) })
                    && reply(&open) == chars
                {
                    return views;
                }
            }
            Update::Answer { reply, .. } if !matches!(reply, Reply::Worker(Ok(_))) => {
                panic!("{reply:?}")
            }
            _ => {}
        }
    }
}

/// Updates until the session's row says `turn` ended.
async fn ended(updates: &mut mpsc::UnboundedReceiver<Update>, session: SessionId, turn: u32) {
    loop {
        match updates.recv().await.expect("the engine stopped") {
            Update::Sessions { upserted, .. }
                if upserted.iter().any(|s| {
                    s.id == session && s.running.is_none() && s.ended == Some(TurnId(turn))
                }) =>
            {
                return;
            }
            Update::Answer { reply, .. } if !matches!(reply, Reply::Worker(Ok(_))) => {
                panic!("{reply:?}")
            }
            _ => {}
        }
    }
}

/// Until the open `session` shows `chars` of the reply after `turn`, or,
/// when not followed, its row says `turn` ended; how many views came.
async fn done(
    updates: &mut mpsc::UnboundedReceiver<Update>,
    session: SessionId,
    chars: usize,
    turn: u32,
) -> u32 {
    if follow() {
        shown(updates, session, chars).await
    } else {
        ended(updates, session, turn).await;
        0
    }
}

/// One run with `agent`: a session started, opened and followed live;
/// then a second turn, measured. Its reply goes on the first's (the fake
/// agent names its reply the same in every turn), as a long reply grows.
async fn run(
    engine: &Engine,
    updates: &mut mpsc::UnboundedReceiver<Update>,
    host: DeviceId,
    root: &Path,
    agent: &str,
) {
    let cwd = tempfile::tempdir().unwrap();
    engine.ask(
        host,
        1,
        Ask::Create(NewSession {
            agent: agent.to_owned(),
            place: Place::Directory {
                path: cwd.path().to_str().unwrap().to_owned(),
            },
            mode: None,
            prompt: text("go"),
        }),
    );
    let session = loop {
        match updates.recv().await.expect("the engine stopped") {
            Update::Answer {
                reply: Reply::Created { session },
                ..
            } => break session,
            Update::Answer { reply, .. } => panic!("{reply:?}"),
            _ => {}
        }
    };
    if follow() {
        engine.open(host, session);
    }
    let want = expected();
    tokio::time::timeout(LIMIT, done(updates, session, want, 1))
        .await
        .unwrap_or_else(|_| panic!("{agent}: the first reply did not arrive within {LIMIT:?}"));

    let Ok(Found::Live { record, .. }) = presence::probe(&workers_dir(root), session) else {
        panic!("{agent}: the worker is gone");
    };
    let worker = record.pid.to_string();
    let (mine, theirs) = (cpu("self"), cpu(&worker));
    let before = threads(&worker);
    let started = Instant::now();
    engine.ask(
        host,
        2,
        Ask::Command {
            session,
            command: SessionCommand::Prompt {
                id: PromptId([2; 16]),
                content: text("again"),
            },
        },
    );
    let views = tokio::time::timeout(LIMIT, done(updates, session, 2 * want, 2))
        .await
        .unwrap_or_else(|_| panic!("{agent}: the second reply did not arrive within {LIMIT:?}"));
    let wall = started.elapsed();
    let mine = cpu("self").saturating_sub(mine);
    let theirs = cpu(&worker).saturating_sub(theirs);
    let spent: Vec<String> = threads(&worker)
        .into_iter()
        .filter_map(|(name, t)| {
            let was = before
                .iter()
                .find(|(n, _)| *n == name)
                .map_or(Duration::ZERO, |b| b.1);
            let t = t.saturating_sub(was);
            (!t.is_zero()).then(|| format!("{name} {:.0} ms", t.as_secs_f64() * 1e3))
        })
        .collect();
    let n = chunks();
    let mut paced = pace().map_or(String::new(), |p| format!(" at {p}/s"));
    if !follow() {
        paced.push_str(", unfollowed,");
    }
    #[expect(clippy::print_stdout, reason = "a benchmark reports")]
    {
        println!(
            "stream {agent}: {n}+{n} chunks{paced} done in {:.0} ms; \
             cpu: worker {:.0} ms, this process {:.0} ms; {views} views",
            wall.as_secs_f64() * 1e3,
            theirs.as_secs_f64() * 1e3,
            mine.as_secs_f64() * 1e3,
        );
        println!("  worker threads: {}", spent.join(", "));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a benchmark: run `cargo xtask bench`"]
async fn one_long_reply_reaches_the_phone() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure(&root);
    let _logs = Logs(root.clone());
    let (host, peers, _seen) = start_daemon(&root).await;
    let phone = dir.path().join("phone");
    let (tx, mut updates) = mpsc::unbounded_channel();
    let engine = Engine::start(
        MemDialer { host, peers },
        PhoneHosts::open(&phone.join("hosts.db")).unwrap(),
        Mirror::open(&phone.join("mirror.db"), &core_schema::SCHEMA_HASH).unwrap(),
        move |u| {
            let _ = tx.send(u);
        },
    )
    .unwrap();
    engine.add_host("desk".to_owned());
    while !matches!(
        updates.recv().await,
        Some(Update::Hosts { ref hosts, .. }) if hosts.iter().any(|h| h.id == host && h.linked)
    ) {}
    for agent in ["v1", "v2"] {
        run(&engine, &mut updates, host, &root, agent).await;
    }
}
