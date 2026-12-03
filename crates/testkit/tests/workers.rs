//! Real processes (design §6, P5 acceptance): cockpitd, acp-worker and the
//! fake agent, killed the way a user or the OS kills them (SIGKILL on
//! Linux, `TerminateProcess` — Task Manager's "End task" — on Windows).
//!
//! Needs the binaries: run through `cargo xtask e2e`, which builds them and
//! sets `COCKPIT_BIN_DIR`.

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use core_ports::{
    FrameSink as _, FrameSource as _, SplitDuplex as _, WorkerEndpoint, WorkerIpc as _,
};
use core_schema::codec;
use core_schema::event::{BlockContent, Decision, Event};
use core_schema::hex::hex;
use core_schema::ids::{DeviceId, FenceEpoch, PromptId, RequestId, Seq, SessionId, TurnId};
use core_schema::live::LiveBody;
use core_schema::worker::{
    FromWorker, ToWorker, WORKER_SCHEMA_HASH, WorkerError, WorkerHello, WorkerReply, WorkerRequest,
};
use ipc_local::LocalIpc;
use ipc_local::presence::{self, Found};
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(30);

fn bin(name: &str) -> PathBuf {
    let dir = std::env::var_os("COCKPIT_BIN_DIR").expect("run through `cargo xtask e2e`");
    PathBuf::from(dir).join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// A session ID no other run on this machine uses (pipe names are global
/// on Windows).
fn session(n: u8) -> SessionId {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let mut random = [n; 10];
    random[1..5].copy_from_slice(&std::process::id().to_be_bytes());
    random[5..9].copy_from_slice(&now.subsec_nanos().to_be_bytes());
    SessionId::from_v7(u64::try_from(now.as_millis()).unwrap(), random)
}

/// A process killed when the test ends, however it ends.
struct Process(Child);

impl Process {
    fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Daemon {
    process: Process,
    lines: std_mpsc::Receiver<String>,
    /// Said, in any order.
    seen: std::cell::RefCell<Vec<String>>,
}

impl Daemon {
    fn start(root: &Path) -> Self {
        let mut child = Command::new(bin("cockpitd"))
            .arg("--root")
            .arg(root)
            .stdout(Stdio::piped())
            .stderr(log_file(root, "cockpitd"))
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = std_mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            process: Process(child),
            lines,
            seen: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// Waits until the daemon has said `line`, in any order with others.
    fn expect(&self, line: &str) {
        if self.seen.borrow().iter().any(|l| l == line) {
            return;
        }
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let got = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("cockpitd never said `{line}`: {e}"));
            let found = got == line;
            self.seen.borrow_mut().push(got);
            if found {
                return;
            }
        }
    }
}

/// Prints every process's log if the test fails.
struct Logs(PathBuf);

impl Drop for Logs {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&self.0) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "log") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                #[expect(clippy::print_stderr, reason = "the failing test's evidence")]
                {
                    eprintln!("--- {}\n{text}", path.display());
                }
            }
        }
    }
}

fn log_file(root: &Path, name: &str) -> std::fs::File {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(format!("{name}.log")))
        .unwrap()
}

fn workers_dir(root: &Path) -> PathBuf {
    root.join("run").join("workers")
}

fn start_worker(root: &Path, cwd: &Path, id: SessionId, protocol: &str, scenario: &str) -> Process {
    let child = Command::new(bin("acp-worker"))
        .arg("run")
        .arg("--root")
        .arg(root)
        .args(["--session", &hex(&id.0), "--agent", "fake", "--cwd"])
        .arg(cwd)
        .arg("--")
        .arg(bin("fake-acp-agent"))
        .args([protocol, scenario])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log_file(root, &hex(&id.0)))
        .spawn()
        .unwrap();
    Process(child)
}

/// A client connection to one worker.
struct Client {
    sink: <ipc_local::LocalStream as core_ports::SplitDuplex>::Sink,
    frames: mpsc::UnboundedReceiver<FromWorker>,
    next_id: u32,
}

impl Client {
    async fn connect(root: &Path, id: SessionId) -> Self {
        let deadline = Instant::now() + WAIT;
        let endpoint = loop {
            if let Found::Live { record, .. } = presence::probe(&workers_dir(root), id).unwrap() {
                break WorkerEndpoint(record.endpoint);
            }
            assert!(Instant::now() < deadline, "the worker never came up");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let mut stream = LocalIpc.connect(&endpoint).await.unwrap();
        let hello = WorkerHello {
            schema_hash: WORKER_SCHEMA_HASH,
            build_version: "e2e".to_owned(),
            session: None,
        };
        assert_eq!(
            ipc_local::hello(&mut stream, &hello).await.unwrap().session,
            Some(id)
        );
        let (sink, mut source) = stream.split();
        let (tx, frames) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok(Some(frame)) = source.recv().await {
                if tx.send(codec::decode(&frame).unwrap()).is_err() {
                    return;
                }
            }
        });
        let mut client = Self {
            sink,
            frames,
            next_id: 0,
        };
        let caught_up = client
            .ask(WorkerRequest::Subscribe {
                after: Seq(0),
                arbiter: false,
            })
            .await;
        assert!(matches!(caught_up, Ok(WorkerReply::CaughtUp { .. })));
        client
    }

    async fn until<T>(&mut self, mut pick: impl FnMut(&FromWorker) -> Option<T>) -> T {
        tokio::time::timeout(WAIT, async {
            loop {
                let frame = self.frames.recv().await.expect("the worker went away");
                if let Some(found) = pick(&frame) {
                    return found;
                }
            }
        })
        .await
        .expect("timed out")
    }

    async fn ask(&mut self, request: WorkerRequest) -> Result<WorkerReply, WorkerError> {
        self.next_id += 1;
        let id = self.next_id;
        self.sink
            .send(codec::encode(&ToWorker { id, request }))
            .await
            .unwrap();
        self.until(|f| match f {
            FromWorker::Reply { id: got, outcome } if *got == id => Some(outcome.clone()),
            _ => None,
        })
        .await
    }

    async fn event<T>(&mut self, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        self.until(|f| match f {
            FromWorker::Live(LiveBody::Event(p)) => pick(&p.event),
            _ => None,
        })
        .await
    }

    async fn prompt(&mut self, n: u8) {
        let reply = self
            .ask(WorkerRequest::Prompt {
                id: PromptId([n; 16]),
                content: vec![core_schema::event::Block {
                    id: core_schema::ids::BlockId(0),
                    content: BlockContent::Text("go".to_owned()),
                }],
            })
            .await;
        assert!(
            matches!(
                reply,
                Ok(WorkerReply::PromptAccepted { .. } | WorkerReply::PromptQueued { .. })
            ),
            "{reply:?}"
        );
    }

    /// The text the fake agent said about coordination in `turn`.
    async fn coordination(&mut self, turn: TurnId) -> String {
        let mut said = String::new();
        loop {
            let event = self
                .event(|e| match e {
                    Event::MessageUpsert(m) if m.id.0 == "coordination" => Some(e.clone()),
                    Event::TurnEnded { turn: t, .. } if *t == turn => Some(e.clone()),
                    _ => None,
                })
                .await;
            match event {
                Event::MessageUpsert(m) => {
                    said = m
                        .blocks
                        .iter()
                        .filter_map(|b| match &b.content {
                            BlockContent::Text(t) => Some(t.as_str()),
                            _ => None,
                        })
                        .collect();
                }
                _ => return said,
            }
        }
    }

    async fn asked(&mut self) -> (RequestId, FenceEpoch) {
        self.event(|e| match e {
            Event::ApprovalRequested(r) => Some((r.request_id, r.fence_epoch)),
            _ => None,
        })
        .await
    }

    async fn shutdown(mut self) {
        let reply = self.ask(WorkerRequest::Shutdown).await;
        assert_eq!(reply, Ok(WorkerReply::ShuttingDown));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn killed_daemons_and_workers_are_found_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let (a, b, c) = (session(0xa), session(0xb), session(0xc));

    let daemon = Daemon::start(root);
    let _worker_a = start_worker(root, cwd.path(), a, "v2", "claim");
    let mut worker_b = start_worker(root, cwd.path(), b, "v1", "ask");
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
    let _worker_c = start_worker(root, cwd.path(), c, "v1", "claim");
    let mut client_c = Client::connect(root, c).await;
    daemon.expect(&format!("live {}", hex(&c.0)));
    client_c.prompt(1).await;
    let said = client_c.coordination(TurnId(1)).await;
    assert!(
        said.contains(&format!("held by session {}", hex(&a.0))),
        "{said}"
    );

    // B's session resumes; the decision asked of the dead worker is stale.
    let _worker_b = start_worker(root, cwd.path(), b, "v1", "ask");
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
