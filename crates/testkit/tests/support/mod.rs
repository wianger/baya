//! Real processes for tests: the daemon, workers, agents and a worker
//! client. The binaries come from `cargo xtask e2e` (`COCKPIT_BIN_DIR`).

#![allow(dead_code, reason = "each test uses part of the support")]

pub(crate) mod phone;

use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use core_ports::{
    FrameSink as _, FrameSource as _, SplitDuplex as _, WorkerEndpoint, WorkerIpc as _,
};
use core_schema::codec;
use core_schema::event::{BlockContent, Event};
use core_schema::hex::hex;
use core_schema::ids::{FenceEpoch, PromptId, RequestId, Seq, SessionId, TurnId};
use core_schema::live::LiveBody;
use core_schema::worker::{
    FromWorker, ToWorker, WORKER_SCHEMA_HASH, WorkerError, WorkerHello, WorkerReply, WorkerRequest,
};
use ipc_local::LocalIpc;
use ipc_local::presence::{self, Found};
use net_tailscale::fake::{FakeNode, FakeServer, FakeTailnet};
use tokio::sync::mpsc;

pub(crate) const WAIT: Duration = Duration::from_secs(30);

pub(crate) fn bin(name: &str) -> PathBuf {
    let dir = std::env::var_os("COCKPIT_BIN_DIR").expect("run through `cargo xtask e2e`");
    PathBuf::from(dir).join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// A session ID no other run on this machine uses (pipe names are global
/// on Windows).
pub(crate) fn session(n: u8) -> SessionId {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let mut random = [n; 10];
    random[1..5].copy_from_slice(&std::process::id().to_be_bytes());
    random[5..9].copy_from_slice(&now.subsec_nanos().to_be_bytes());
    SessionId::from_v7(u64::try_from(now.as_millis()).unwrap(), random)
}

/// A process killed when the test ends, however it ends.
pub(crate) struct Process(pub(crate) Child);

impl Process {
    pub(crate) fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Process {
    /// Stops every thread of the process, which keeps its locks and
    /// connections: a hung program.
    pub(crate) fn suspend(&self) {
        freeze(self.0.id(), true);
    }

    pub(crate) fn resume(&self) {
        freeze(self.0.id(), false);
    }
}

#[cfg(unix)]
fn freeze(pid: u32, stop: bool) {
    use rustix::process::{Pid, Signal, kill_process};
    let pid = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    kill_process(pid, if stop { Signal::STOP } else { Signal::CONT }).unwrap();
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "suspending threads is only offered as Win32 calls"
)]
fn freeze(pid: u32, stop: bool) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME,
    };
    // SAFETY: plain Win32 calls on handles this function opens and closes.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        assert_ne!(snapshot, INVALID_HANDLE_VALUE, "no thread snapshot");
        let mut entry = THREADENTRY32 {
            dwSize: u32::try_from(size_of::<THREADENTRY32>()).unwrap(),
            ..std::mem::zeroed()
        };
        let mut more = Thread32First(snapshot, &raw mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    if stop {
                        SuspendThread(thread);
                    } else {
                        ResumeThread(thread);
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &raw mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) struct Daemon {
    pub(crate) process: Process,
    lines: std_mpsc::Receiver<String>,
    /// Said, in any order.
    seen: std::cell::RefCell<Vec<String>>,
}

/// The Tailnet users whose untagged devices are clients in every test.
pub(crate) const CLIENT_USER: i64 = 1;
/// The owner of the tagged devices.
pub(crate) const TAG_OWNER: i64 = 99;
pub(crate) const HOST_TAG: &str = "tag:cockpit-host";
pub(crate) const PUSH_TAG: &str = "tag:cockpit-push";

/// A LocalAPI endpoint of this test run named `name`: a socket in `dir` on
/// Unix, a pipe on Windows (pipe names are global).
pub(crate) fn endpoint(dir: &Path, name: &str) -> String {
    if cfg!(windows) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        format!(r"\\.\pipe\cockpit-e2e-{}-{now}-{name}", std::process::id())
    } else {
        dir.join(format!("{name}.sock")).display().to_string()
    }
}

/// The `[tailnet]` table of a process whose LocalAPI is at `endpoint`.
pub(crate) fn tailnet_toml(endpoint: &str) -> String {
    format!(
        "[tailnet]\nusers = [{CLIENT_USER}]\nhost_tag = {HOST_TAG:?}\npush_tag = {PUSH_TAG:?}\n\
         localapi = {endpoint:?}\n"
    )
}

/// A test's Tailnet: its devices on `127.0.<subnet>.x`, each process's
/// LocalAPI served from it.
pub(crate) struct FakeNet {
    pub(crate) net: FakeTailnet,
    subnet: u8,
    dir: PathBuf,
    servers: Vec<FakeServer>,
}

impl FakeNet {
    /// `subnet` keeps the test's addresses apart from every other test's.
    pub(crate) fn new(subnet: u8, dir: &Path) -> Self {
        Self {
            net: FakeTailnet::new(),
            subnet,
            dir: dir.to_owned(),
            servers: Vec::new(),
        }
    }

    pub(crate) fn ip(&self, n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(127, 0, self.subnet, n))
    }

    /// A host `id` at `.n`.
    pub(crate) fn host(&self, id: &str, n: u8) -> FakeNode {
        let node = FakeNode::new(id, self.ip(n), TAG_OWNER).tagged(HOST_TAG);
        self.net.upsert(node.clone());
        node
    }

    /// The push relay `id` at `.n`.
    pub(crate) fn relay(&self, id: &str, n: u8) -> FakeNode {
        let node = FakeNode::new(id, self.ip(n), TAG_OWNER).tagged(PUSH_TAG);
        self.net.upsert(node.clone());
        node
    }

    /// A phone `id` at `.n`.
    pub(crate) fn phone(&self, id: &str, n: u8) -> FakeNode {
        let node = FakeNode::new(id, self.ip(n), CLIENT_USER);
        self.net.upsert(node.clone());
        node
    }

    /// Serves node `id`'s LocalAPI: the `[tailnet]` table that reaches it.
    pub(crate) fn serve(&mut self, id: &str) -> String {
        let endpoint = endpoint(&self.dir, &format!("lapi-{id}"));
        self.servers.push(self.net.serve(id, &endpoint).unwrap());
        tailnet_toml(&endpoint)
    }
}

/// Appends `text` to `root`'s `cockpit.toml`.
pub(crate) fn configure(root: &Path, text: &str) {
    std::fs::create_dir_all(root).unwrap();
    let config = root.join("cockpit.toml");
    let mut old = std::fs::read_to_string(&config).unwrap_or_default();
    old.push_str(text);
    std::fs::write(&config, old).unwrap();
}

impl Daemon {
    /// Starts cockpitd on `root`. Unless its `cockpit.toml` has a
    /// `[tailnet]`, it is host `host1` of a Tailnet it never reaches: its
    /// local duties go on without it.
    pub(crate) fn start(root: &Path) -> Self {
        let text = std::fs::read_to_string(root.join("cockpit.toml")).unwrap_or_default();
        if !text.contains("[tailnet]") {
            configure(root, &tailnet_toml(&endpoint(root, "no-tailscaled")));
            if !root.join("host").exists() {
                std::fs::write(root.join("host"), "host1\n").unwrap();
            }
        }
        let mut child = Command::new(bin("cockpitd"))
            .arg("--root")
            .arg(root)
            .stdout(Stdio::piped())
            .stderr(log_file(root, "cockpitd"))
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = std_mpsc::channel();
        // What it reported, for the logs a failing test prints.
        let mut reports = log_file(root, "cockpitd-reports");
        std::thread::spawn(move || {
            for line in stdout.lines() {
                let Ok(line) = line else { return };
                let _ = writeln!(reports, "{line}");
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

    /// Waits for a line starting with `prefix`; the rest of it.
    pub(crate) fn line(&self, prefix: &str) -> String {
        if let Some(line) = self.seen.borrow().iter().find(|l| l.starts_with(prefix)) {
            return line[prefix.len()..].to_owned();
        }
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let got = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("cockpitd never said `{prefix}…`: {e}"));
            let rest = got.strip_prefix(prefix).map(str::to_owned);
            self.seen.borrow_mut().push(got);
            if let Some(rest) = rest {
                return rest;
            }
        }
    }

    /// Waits until the daemon has said `line`, in any order with others.
    pub(crate) fn expect(&self, line: &str) {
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
pub(crate) struct Logs(pub(crate) PathBuf);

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

pub(crate) fn log_file(root: &Path, name: &str) -> std::fs::File {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(format!("{name}.log")))
        .unwrap()
}

pub(crate) fn workers_dir(root: &Path) -> PathBuf {
    root.join("run").join("workers")
}

/// A test's directory. Workers outlive cockpitd by design, so when it goes,
/// every worker still running under it is asked to shut down and waited
/// for: a test leaves no process behind, and no locked file to delete.
pub(crate) struct Scratch(tempfile::TempDir);

pub(crate) fn scratch() -> Scratch {
    Scratch(tempfile::tempdir().unwrap())
}

impl Scratch {
    pub(crate) fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let mut dirs = Vec::new();
        find_workers(self.0.path(), 0, &mut dirs);
        if dirs.is_empty() {
            return;
        }
        // Drop may run on a runtime's thread, which cannot block on another.
        let stuck = std::thread::scope(|s| {
            s.spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(reap(&dirs))
            })
            .join()
            .unwrap()
        });
        if !std::thread::panicking() {
            assert!(stuck.is_empty(), "workers that would not stop: {stuck:?}");
        }
    }
}

/// Every `run/workers` directory under `dir`, a few levels down.
fn find_workers(dir: &Path, depth: u32, found: &mut Vec<PathBuf>) {
    let workers = workers_dir(dir);
    if workers.is_dir() {
        found.push(workers);
    }
    if depth == 3 {
        return;
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            find_workers(&entry.path(), depth + 1, found);
        }
    }
}

/// Stops every live worker in `dirs`; returns those that would not stop.
async fn reap(dirs: &[PathBuf]) -> Vec<SessionId> {
    let mut stuck = Vec::new();
    for dir in dirs {
        for found in presence::scan(dir).unwrap_or_default() {
            let Found::Live { session, record } = found else {
                continue;
            };
            let endpoint = WorkerEndpoint(record.endpoint);
            if tokio::time::timeout(Duration::from_secs(2), stop(&endpoint))
                .await
                .is_err()
            {
                stuck.push(session);
                continue;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if !matches!(presence::probe(dir, session), Ok(Found::Live { .. })) {
                    break;
                }
                if Instant::now() > deadline {
                    stuck.push(session);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    stuck
}

async fn stop(endpoint: &WorkerEndpoint) {
    let Ok(mut stream) = LocalIpc.connect(endpoint).await else {
        return;
    };
    let hello = WorkerHello {
        schema_hash: WORKER_SCHEMA_HASH,
        build_version: "e2e".to_owned(),
        session: None,
    };
    if ipc_local::hello(&mut stream, &hello).await.is_err() {
        return;
    }
    let (mut sink, mut source) = stream.split();
    let request = ToWorker {
        id: 1,
        request: WorkerRequest::Shutdown,
    };
    if sink.send(codec::encode(&request)).await.is_err() {
        return;
    }
    while let Ok(Some(frame)) = source.recv().await {
        if matches!(
            codec::decode::<FromWorker>(&frame),
            Ok(FromWorker::Reply { id: 1, .. })
        ) {
            return;
        }
    }
}

pub(crate) fn text(s: &str) -> Vec<core_schema::event::Block> {
    vec![core_schema::event::Block {
        id: core_schema::ids::BlockId(0),
        content: BlockContent::Text(s.to_owned()),
    }]
}

/// The fake agent's command line.
pub(crate) fn fake(protocol: &str, scenario: &str) -> Vec<OsString> {
    vec![
        bin("fake-acp-agent").into(),
        protocol.into(),
        scenario.into(),
    ]
}

pub(crate) fn start_worker(root: &Path, cwd: &Path, id: SessionId, agent: &[OsString]) -> Process {
    let child = Command::new(bin("acp-worker"))
        .arg("run")
        .arg("--root")
        .arg(root)
        .args(["--session", &hex(&id.0), "--agent", "e2e", "--cwd"])
        .arg(cwd)
        .arg("--")
        .args(agent)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log_file(root, &hex(&id.0)))
        .spawn()
        .unwrap();
    Process(child)
}

/// A client connection to one worker.
pub(crate) struct Client {
    sink: <ipc_local::LocalStream as core_ports::SplitDuplex>::Sink,
    frames: mpsc::UnboundedReceiver<FromWorker>,
    next_id: u32,
    /// How long any one wait may take.
    pub(crate) wait: Duration,
    /// Every adapter gap the worker reported, as raw JSON.
    pub(crate) gaps: Vec<String>,
}

impl Client {
    pub(crate) async fn connect(root: &Path, id: SessionId) -> Self {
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
            wait: WAIT,
            gaps: Vec::new(),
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

    /// The first frame `pick` takes. A timeout names the caller and the
    /// last frames that came instead.
    #[track_caller]
    pub(crate) fn until<T>(
        &mut self,
        pick: impl FnMut(&FromWorker) -> Option<T>,
    ) -> impl Future<Output = T> {
        let caller = std::panic::Location::caller();
        self.until_from(caller, pick)
    }

    async fn until_from<T>(
        &mut self,
        caller: &'static std::panic::Location<'static>,
        mut pick: impl FnMut(&FromWorker) -> Option<T>,
    ) -> T {
        let (frames, gaps) = (&mut self.frames, &mut self.gaps);
        let mut recent: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        let waited = tokio::time::timeout(self.wait, async {
            loop {
                let frame = frames.recv().await.expect("the worker went away");
                if recent.len() == 8 {
                    recent.pop_front();
                }
                let mut shown = format!("{frame:?}");
                shown.truncate(300);
                recent.push_back(shown);
                if let FromWorker::Live(LiveBody::Event(p)) = &frame
                    && let Event::Notice(n) = &p.event
                    && let core_schema::event::NoticeSource::AdapterGap { raw } = &n.source
                {
                    gaps.push(raw.clone());
                }
                if let Some(found) = pick(&frame) {
                    return found;
                }
            }
        })
        .await;
        waited.unwrap_or_else(|_| {
            panic!(
                "timed out waiting at {caller}; the last frames:\n{}",
                Vec::from(recent).join("\n")
            )
        })
    }

    pub(crate) async fn ask(&mut self, request: WorkerRequest) -> Result<WorkerReply, WorkerError> {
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

    pub(crate) async fn event<T>(&mut self, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        self.until(|f| match f {
            FromWorker::Live(LiveBody::Event(p)) => pick(&p.event),
            _ => None,
        })
        .await
    }

    pub(crate) async fn prompt(&mut self, n: u8) {
        self.prompt_text(n, "go").await;
    }

    pub(crate) async fn prompt_text(&mut self, n: u8, text: &str) {
        let reply = self
            .ask(WorkerRequest::Prompt {
                id: PromptId([n; 16]),
                content: self::text(text),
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
    pub(crate) async fn coordination(&mut self, turn: TurnId) -> String {
        self.said(turn, "coordination").await
    }

    /// The text of the last message whose ID starts with `prefix`, said
    /// before `turn` ended.
    pub(crate) async fn said(&mut self, turn: TurnId, prefix: &str) -> String {
        let mut said = String::new();
        loop {
            let event = self
                .event(|e| match e {
                    Event::MessageUpsert(m) if m.id.0.starts_with(prefix) => Some(e.clone()),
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

    pub(crate) async fn asked(&mut self) -> (RequestId, FenceEpoch) {
        self.event(|e| match e {
            Event::ApprovalRequested(r) => Some((r.request_id, r.fence_epoch)),
            _ => None,
        })
        .await
    }

    pub(crate) async fn shutdown(mut self) {
        let reply = self.ask(WorkerRequest::Shutdown).await;
        assert_eq!(reply, Ok(WorkerReply::ShuttingDown));
    }
}
