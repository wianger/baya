//! The phone's engine against collied (design §7, §9, P7): the engine of
//! mobile-ffi, linked in memory to collied in this process with its
//! workers, the fake agent and a private hc core.
//!
//! - The host's greeting, a session started and driven from the engine,
//!   opened: its history, then live; an upload.
//! - Started again without the host, the engine shows the open session
//!   from `mirror.db`, and knows the host from `hosts.db`.
//! - A terminal run, attached, typed into and killed.
//! - The host's desktop asked for, paired with and let go.
//!
//! Needs the binaries and hc: run through `cargo xtask e2e`.

mod support;

#[path = "../../term-herdr/tests/common/isolated.rs"]
mod isolated;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use collied::daemon::Handle;
use core_ports::ScreenPairing;
use core_reducer::{SessionView, TimelineItem};
use core_schema::collab::Liveness;
use core_schema::control::{NewSession, PathKind, Place, Reply, SessionCommand};
use core_schema::event::{BlockContent, Closed, ImageRef, Role, StateField, StateKey};
use core_schema::ids::{DeviceId, PromptId, RunId, SessionId, TermId};
use core_schema::prompt::Part;
use core_schema::run::{NewRun, RunAgent, RunMember, Stage};
use isolated::Isolated;
use mobile_ffi::engine::{Ask, DialFailure, Dialer, Engine, Phase, RunTerm, Update};
use store_sqlite::{Mirror, PhoneHosts};
use support::phone::{Phone, configure_echo, start_daemon, start_daemon_with};
use support::{Logs, WAIT, text};
use testkit::contract::row_text;
use testkit::{FAKE_SCREEN_PORT, FAKE_SCREEN_SIZE, FakeScreenBackend, MemTransport, ScreenCall};
use tokio::sync::mpsc;

/// Reaches collied at the address `desk`, while it is up.
struct MemDialer {
    host: DeviceId,
    peers: Handle,
    up: Arc<AtomicBool>,
}

impl Dialer for MemDialer {
    type Link = MemTransport;

    fn dial(
        &self,
        address: &str,
    ) -> impl Future<Output = Result<MemTransport, DialFailure>> + Send {
        let dialed = if address != "desk" || !self.up.load(Ordering::Acquire) {
            Err(DialFailure::Failed(format!("{address} does not answer")))
        } else {
            let me = Phone::known(1);
            let (mine, theirs) =
                MemTransport::pair(self.host, me.id, core_schema::net::LinkKind::ClientHost);
            self.peers.serve(mine, me);
            Ok(theirs)
        };
        std::future::ready(dialed)
    }
}

/// What the engine reports, as the app takes it: each open session's view
/// is kept up to date with what changed in it.
struct Updates {
    rx: mpsc::UnboundedReceiver<Update>,
    views: BTreeMap<SessionId, Shown>,
}

/// An open session as the app shows it.
#[derive(Clone, Debug)]
struct Shown {
    view: SessionView,
    phase: Phase,
}

impl Updates {
    async fn recv(&mut self) -> Update {
        let update = self.rx.recv().await.expect("the engine stopped");
        if let Update::Session(open) = &update {
            let shown = self.views.entry(open.session).or_insert_with(|| Shown {
                view: SessionView::default(),
                phase: open.phase.clone(),
            });
            shown.view.apply(open.changes.clone());
            shown.phase = open.phase.clone();
        }
        update
    }
}

/// An engine on the stores under `dir`, and what it reports.
fn start(dir: &Path, dialer: MemDialer) -> (Engine, Updates) {
    let hosts = PhoneHosts::open(&dir.join("hosts.db")).unwrap();
    let mirror = Mirror::open(&dir.join("mirror.db")).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let engine = Engine::start(dialer, hosts, mirror, move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    (
        engine,
        Updates {
            rx,
            views: BTreeMap::new(),
        },
    )
}

/// The next update `pick` takes.
async fn until<T>(updates: &mut Updates, mut pick: impl FnMut(&Update) -> Option<T>) -> T {
    let mut seen = Vec::new();
    let found = tokio::time::timeout(WAIT, async {
        loop {
            let update = updates.recv().await;
            if let Some(found) = pick(&update) {
                return found;
            }
            seen.push(update);
        }
    })
    .await;
    found.unwrap_or_else(|_| {
        let last: Vec<_> = seen.iter().rev().take(6).collect();
        panic!("timed out; the last updates: {last:#?}")
    })
}

/// The open session once `wanted` accepts how the app shows it.
async fn session(updates: &mut Updates, wanted: impl Fn(&Shown) -> bool) -> Shown {
    let found = tokio::time::timeout(WAIT, async {
        loop {
            if let Update::Session(open) = updates.recv().await
                && let Some(shown) = updates.views.get(&open.session)
                && wanted(shown)
            {
                return shown.clone();
            }
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("timed out; the app shows {:#?}", updates.views))
}

/// Every text block of an open session, in order.
fn texts(open: &Shown) -> Vec<String> {
    open.view
        .timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Message(m) => Some(m),
            TimelineItem::Event(_) => None,
        })
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match &b.content {
            BlockContent::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn says(text: &'static str) -> impl Fn(&Shown) -> bool {
    move |open| texts(open).iter().any(|t| t == text)
}

/// Waits until the engine is linked to `host` alone, sees its agent, and
/// has been told who this phone is.
async fn linked(updates: &mut Updates, host: DeviceId) {
    until(updates, |u| match u {
        // The host also says who this phone is.
        Update::Hosts {
            hosts,
            unreached,
            me,
        } => (hosts.len() == 1
            && hosts[0].id == host
            && hosts[0].linked
            && hosts[0].agents == ["echo"]
            && unreached.is_empty()
            && *me == Some(Phone::known(1).id))
        .then_some(()),
        _ => None,
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn the_engine_drives_mirrors_and_remembers_a_session() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let phone = dir.path().join("phone");
    let cwd = tempfile::tempdir().unwrap();
    let (host, peers, _seen) = start_daemon(&root).await;
    let up = Arc::new(AtomicBool::new(true));
    let dialer = |up: &Arc<AtomicBool>| MemDialer {
        host,
        peers: peers.clone(),
        up: up.clone(),
    };

    let (engine, mut updates) = start(&phone, dialer(&up));
    engine.add_host("desk".to_owned(), 0);
    linked(&mut updates, host).await;

    // Started and opened: history, then live.
    engine.ask(
        host,
        1,
        Ask::Create(NewSession {
            session: testkit::new_session(),
            agent: "echo".to_owned(),
            place: Place::Directory {
                path: cwd.path().to_str().unwrap().to_owned(),
            },
            mode: None,
            prompt: text("hello"),
            prompt_id: PromptId([1; 16]),
            shell: None,
        }),
    );
    let id = until(&mut updates, |u| match u {
        Update::Answer {
            ticket: 1,
            reply: Reply::Created { session },
        } => Some(*session),
        Update::Answer { ticket: 1, reply } => panic!("{reply:?}"),
        _ => None,
    })
    .await;
    engine.open(host, id);
    session(&mut updates, |o| {
        o.phase == Phase::Live && says("echo: hello")(o)
    })
    .await;
    drive(&engine, &mut updates, host, id).await;
    #[cfg(unix)]
    watch_lost_while_the_worker_runs(&engine, &mut updates, &root, host, id).await;

    // Offline, started again: the mirror and the host it knew, saying why
    // it is not reached.
    up.store(false, Ordering::Release);
    engine.ask(
        host,
        3,
        Ask::Command {
            session: id,
            command: SessionCommand::Shutdown,
        },
    );
    session(&mut updates, |o| o.phase == Phase::Settled).await;
    // Dropped, the engine lets go of every link.
    drop(engine);
    let (engine, mut updates) = start(&phone, dialer(&up));
    until(&mut updates, |u| match u {
        Update::Hosts {
            hosts, unreached, ..
        } => (hosts.len() == 1
            && hosts[0].id == host
            && !hosts[0].linked
            && hosts[0].problem == Some(DialFailure::Failed("desk does not answer".to_owned()))
            // The address it was added at is its own: not listed beside it.
            && unreached.is_empty())
        .then_some(()),
        _ => None,
    })
    .await;
    engine.open(host, id);
    session(&mut updates, |o| {
        o.phase == Phase::Offline && says("echo: again")(o)
    })
    .await;

    // Back up: the host is linked once, through the address the user
    // added, with nothing left unreached.
    up.store(true, Ordering::Release);
    until(&mut updates, |u| match u {
        Update::Hosts {
            hosts, unreached, ..
        } => (hosts.len() == 1 && hosts[0].linked && unreached.is_empty()).then_some(()),
        _ => None,
    })
    .await;
    drop(engine);
    deleted_while_away(
        &phone,
        &dir.path().join("other phone"),
        host,
        id,
        &dialer,
        &up,
    )
    .await;
}

/// The worker of `id` runs on, but cannot be reached for a watch (its
/// socket is gone): the session is not shown settled, only syncing, and is
/// watched again and again.
#[cfg(unix)]
async fn watch_lost_while_the_worker_runs(
    engine: &Engine,
    updates: &mut Updates,
    root: &Path,
    host: DeviceId,
    id: SessionId,
) {
    let workers = root.join("run").join("workers");
    let Ok(ipc_local::presence::Found::Live { record, .. }) =
        ipc_local::presence::probe(&workers, id)
    else {
        panic!("the worker is not live");
    };
    std::fs::remove_file(&record.endpoint).unwrap();
    engine.close(host, id);
    engine.open(host, id);
    session(updates, |o| o.phase == Phase::Syncing).await;
    // Watched again after a second, failing again: never settled.
    let settled = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if updates_phase(updates).await == Phase::Settled {
                return;
            }
        }
    })
    .await;
    assert!(settled.is_err(), "a running session was shown settled");
}

/// The phase of the next update of an open session.
#[cfg(unix)]
async fn updates_phase(updates: &mut Updates) -> Phase {
    loop {
        if let Update::Session(open) = updates.recv().await {
            return open.phase.clone();
        }
    }
}

/// Deleted from elsewhere while the phone at `phone` was away: when it
/// links again, the session it shows is gone, and so is its mirror.
async fn deleted_while_away(
    phone: &Path,
    other_phone: &Path,
    host: DeviceId,
    id: SessionId,
    dialer: &impl Fn(&Arc<AtomicBool>) -> MemDialer,
    up: &Arc<AtomicBool>,
) {
    let (other, mut told) = start(other_phone, dialer(up));
    other.add_host("desk".to_owned(), 0);
    linked(&mut told, host).await;
    other.ask(
        host,
        4,
        Ask::Delete {
            session: id,
            stop_shells: Vec::new(),
        },
    );
    until(&mut told, |u| match u {
        Update::Answer {
            ticket: 4,
            reply: Reply::Deleted(_),
        } => Some(()),
        Update::Answer { ticket: 4, reply } => panic!("{reply:?}"),
        _ => None,
    })
    .await;
    drop(other);
    up.store(false, Ordering::Release);
    let (engine, mut updates) = start(phone, dialer(up));
    engine.open(host, id);
    session(&mut updates, |o| {
        o.phase == Phase::Offline && says("echo: again")(o)
    })
    .await;
    up.store(true, Ordering::Release);
    session(&mut updates, |o| o.phase == Phase::Gone).await;
    drop(engine);
    let mirror = phone.join("mirror.db");
    let forgotten = tokio::time::timeout(WAIT, async {
        loop {
            let held = Mirror::open(&mirror).unwrap().sessions(host).unwrap();
            if held.is_empty() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(forgotten.is_ok(), "the mirror still holds {id:?}");
}

/// A second turn shows up live; an upload is stored, sent to the agent
/// in a prompt, and the image the agent shows back pulled again.
async fn drive(engine: &Engine, updates: &mut Updates, host: DeviceId, id: SessionId) {
    engine.ask(
        host,
        2,
        Ask::Command {
            session: id,
            command: SessionCommand::Prompt {
                id: PromptId([2; 16]),
                content: text("again"),
            },
        },
    );
    until(updates, |u| match u {
        Update::Answer {
            ticket: 2,
            reply: Reply::Turn { queued: false, .. },
        } => Some(()),
        Update::Answer { ticket: 2, reply } => panic!("{reply:?}"),
        _ => None,
    })
    .await;
    session(updates, says("echo: again")).await;

    let bytes = vec![7; 3 << 20];
    engine.upload(host, 4, "image/png".to_owned(), bytes.clone());
    let hash = until(updates, |u| match u {
        Update::Uploaded { ticket: 4, result } => Some(result.clone().unwrap()),
        _ => None,
    })
    .await;
    assert_eq!(hash.0, *blake3::hash(&bytes).as_bytes());

    engine.ask(
        host,
        5,
        Ask::Command {
            session: id,
            command: SessionCommand::Prompt {
                id: PromptId([5; 16]),
                content: vec![
                    Part::Block(BlockContent::Text("look".to_owned())),
                    Part::Block(BlockContent::Image(ImageRef {
                        blob: hash,
                        size: bytes.len() as u64,
                        mime: "image/png".to_owned(),
                        pixels: None,
                        uri: None,
                    })),
                ],
            },
        },
    );
    // The text and the image are two chunks: shown one after the other.
    let shown = session(updates, |o| says("echo: look")(o) && !images(o).is_empty()).await;
    let image = images(&shown);
    assert_eq!(image.len(), 1, "the agent shows the image back once");
    assert_eq!((image[0].blob, image[0].size), (hash, bytes.len() as u64));
    engine.fetch(host, 6, image[0].blob, image[0].size);
    let pulled = until(updates, |u| match u {
        Update::Fetched { ticket: 6, result } => Some(result.clone().unwrap()),
        _ => None,
    })
    .await;
    assert!(pulled == bytes, "the pulled blob is the uploaded one");
    // A wrong size is refused rather than trusted.
    engine.fetch(host, 7, hash, 5);
    let refused = until(updates, |u| match u {
        Update::Fetched { ticket: 7, result } => Some(result.is_err()),
        _ => None,
    })
    .await;
    assert!(refused, "a wrong size is refused");
    // Cancelled, a fetch is never answered; the next is.
    engine.fetch(host, 8, hash, bytes.len() as u64);
    engine.cancel_fetch(8);
    engine.fetch(host, 9, hash, bytes.len() as u64);
    let pulled = until(updates, |u| match u {
        Update::Fetched { ticket: 8, .. } => panic!("a cancelled fetch was answered"),
        Update::Fetched { ticket: 9, result } => Some(result.clone().unwrap()),
        _ => None,
    })
    .await;
    assert!(pulled == bytes, "the blob after a cancelled one");
}

/// The images agents said in an open session.
fn images(open: &Shown) -> Vec<ImageRef> {
    open.view
        .timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Message(m) if m.role == Role::Agent => Some(m),
            _ => None,
        })
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match &b.content {
            BlockContent::Image(image) => Some(image.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn the_engine_runs_and_watches_a_terminal() {
    let core = Isolated::start("engine");
    let dir = support::scratch();
    let root = dir.path().join("data");
    std::fs::create_dir_all(&root).unwrap();
    let _logs = Logs(root.clone());
    let (host, peers, _seen) = start_daemon_with(&root, core.command.clone(), None).await;
    let up = Arc::new(AtomicBool::new(true));
    let (engine, mut updates) = start(&dir.path().join("phone"), MemDialer { host, peers, up });
    engine.add_host("desk".to_owned(), 0);
    engine.list_terms(host);
    until(&mut updates, |u| match u {
        Update::Terms { terms: Ok(t), .. } => t.is_empty().then_some(()),
        _ => None,
    })
    .await;

    let argv = if cfg!(windows) {
        [
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$e = [char]27; [Console]::Out.Write(\"ready`r`n\"); \
             while ($true) { $l = [Console]::ReadLine(); \
             if ($l -eq 'img') { [Console]::Out.Write(\"${e}_Ga=T,i=5,f=24,s=2,v=1,C=1,q=2;gICA////$e\\\") }; \
             [Console]::Out.Write(\"got $l`r`n\") }",
        ]
        .map(str::to_owned)
        .to_vec()
    } else {
        [
            "sh",
            "-c",
            // No echo: what the program got shows what arrived, and a
            // long paste is not drawn twice.
            // `img` draws a 2×1 picture: grey, then white.
            "stty -echo; printf 'ready\\r\\n'; while read l; do \
             if [ \"$l\" = img ]; then printf '\\033_Ga=T,i=5,f=24,s=2,v=1,C=1,q=2;gICA////\\033\\\\'; fi; \
             printf 'got %s\\r\\n' \"$l\"; done",
        ]
        .map(str::to_owned)
        .to_vec()
    };
    engine.run_term(
        host,
        1,
        RunTerm {
            cwd: core.root().to_string_lossy().into_owned(),
            argv,
            cols: 40,
            rows: 10,
        },
    );
    let term = until(&mut updates, |u| match u {
        Update::Ran { ticket: 1, result } => Some(result.clone().unwrap()),
        _ => None,
    })
    .await;
    let view = engine.new_view();
    engine.attach(host, term, view);
    let shows = |line: &'static str| {
        move |u: &Update| match u {
            Update::Screen { screen, .. }
                if screen.lines.iter().any(|r| row_text(r).trim_end() == line) =>
            {
                Some((screen.cols, screen.rows))
            }
            _ => None,
        }
    };
    assert_eq!(until(&mut updates, shows("ready")).await, (40, 10));
    engine.input(host, term, view, b"typed\r".to_vec());
    until(&mut updates, shows("got typed")).await;

    history_comes_back(&engine, &mut updates, (host, term, view)).await;
    images_come(&engine, &mut updates, (host, term, view)).await;
    // A paste over a frame's limit goes in several frames: the link stays.
    // (Unix: the tty keeps the start of a line that long.)
    #[cfg(unix)]
    {
        let mut paste = vec![b'p'; core_schema::term::MAX_INPUT];
        paste.extend_from_slice(b"\rafter\r");
        engine.input(host, term, view, paste);
        until(&mut updates, shows("got after")).await;
    }
    engine.kill(host, 2, term);
    let (mut killed, mut detached) = (false, false);
    until(&mut updates, |u| {
        match u {
            Update::Killed { ticket: 2, result } => killed = result.clone().map(|()| true).unwrap(),
            Update::Detached { term: t, .. } if *t == term => detached = true,
            _ => {}
        }
        (killed && detached).then_some(())
    })
    .await;
    engine.kill(host, 3, TermId(u32::MAX));
    let refused = until(&mut updates, |u| match u {
        Update::Killed { ticket: 3, result } => Some(result.is_err()),
        _ => None,
    })
    .await;
    assert!(refused, "an unknown terminal was killed");
}

/// An image a program draws is given decoded to the view that wants it;
/// one the terminal does not have fails; the original comes as a PNG.
async fn images_come(
    engine: &Engine,
    updates: &mut Updates,
    (host, term, view): (DeviceId, TermId, u64),
) {
    engine.input(host, term, view, b"img\r".to_vec());
    let key = until(updates, |u| match u {
        Update::Screen { screen, .. } => screen.images.first().map(|d| d.key),
        _ => None,
    })
    .await;
    let nothing = core_schema::ids::ImageKey([0; 32]);
    let want = |key, width, height| mobile_ffi::engine::Wanted { key, width, height };
    // The second, larger than what images in flight may take, waits for
    // the first, then goes alone.
    engine.want_images(
        host,
        term,
        vec![want(key, 2, 1), want(nothing, 8000, 8000)],
        100,
    );
    let (mut drawn, mut failed) = (None, false);
    until(updates, |u| {
        match u {
            Update::Image { key: k, image, .. } if *k == key => drawn.clone_from(image),
            Update::Image {
                key: k,
                image: None,
                ..
            } if *k == nothing => failed = true,
            _ => {}
        }
        (drawn.is_some() && failed).then_some(())
    })
    .await;
    let level = &drawn.unwrap().levels[0];
    assert_eq!((level.width, level.height), (2, 1));
    assert_eq!(
        level.pixels,
        [0x80, 0x80, 0x80, 0xff, 0xff, 0xff, 0xff, 0xff]
    );
    // Wanted again, it comes from what the phone kept.
    engine.want_images(host, term, Vec::new(), 100);
    engine.want_images(host, term, vec![want(key, 2, 1)], 100);
    until(updates, |u| match u {
        Update::Image {
            key: k,
            image: Some(_),
            ..
        } if *k == key => Some(()),
        _ => None,
    })
    .await;
    engine.read_image(host, term, key, 9);
    let png = until(updates, |u| match u {
        Update::ImageRead { ticket: 9, result } => Some(result.clone().unwrap()),
        _ => None,
    })
    .await;
    assert!(
        png.starts_with(b"\x89PNG"),
        "{:?}",
        &png[..8.min(png.len())]
    );
}

/// Rows that scrolled off come back as history, asked for where the view
/// looks.
async fn history_comes_back(
    engine: &Engine,
    updates: &mut Updates,
    (host, term, view): (DeviceId, TermId, u64),
) {
    for i in 0..15 {
        engine.input(host, term, view, format!("h{i}\r").into_bytes());
    }
    let history = until(updates, |u| match u {
        Update::Screen { screen, .. }
            if screen
                .lines
                .iter()
                .any(|r| row_text(r).trim_end() == "got h14") =>
        {
            Some(screen.history)
        }
        _ => None,
    })
    .await;
    assert!(history.top > history.first, "{history:?}");
    engine.look(host, term, history.first, history.top);
    let held = until(updates, |u| match u {
        Update::Backlog { backlog, .. } => {
            let text = |id: u64| {
                backlog
                    .row(core_schema::term::RowId(id))
                    .map(|(row, _)| row_text(row).trim_end().to_owned())
            };
            let all: Vec<String> = (history.first.0..history.top.0).filter_map(text).collect();
            (all.len() as u64 == history.top.0 - history.first.0).then_some(all)
        }
        _ => None,
    })
    .await;
    for line in ["ready", "got typed", "got h0"] {
        assert!(held.iter().any(|l| l == line), "{line} not in {held:#?}");
    }
}

/// The desktop's three calls reach the host's streamer and come back as
/// it answered: the port, then done twice.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn the_engine_asks_for_the_desktop() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let backend = FakeScreenBackend::default();
    let hc = term_herdr::HcCommand {
        program: root.join("no-hc"),
        ..term_herdr::HcCommand::default()
    };
    let (host, peers, _seen) = start_daemon_with(&root, hc, Some(backend.clone())).await;
    // The desktop streams over a direct path only.
    peers.roster(
        vec![Phone::known(1)],
        [(Phone::known(1).id, PathKind::Direct)].into(),
    );
    let up = Arc::new(AtomicBool::new(true));
    let (engine, mut updates) = start(&dir.path().join("phone"), MemDialer { host, peers, up });
    engine.add_host("desk".to_owned(), 0);
    linked(&mut updates, host).await;

    // The hold the start gives is what pairing and stopping name.
    let mut ask = async |ticket, asked| {
        engine.ask(host, ticket, asked);
        until(&mut updates, |u| match u {
            Update::Answer { ticket: t, reply } if *t == ticket => Some(reply.clone()),
            _ => None,
        })
        .await
    };
    let started = ask(1, Ask::ScreenStart).await;
    let Reply::Screen { hold, .. } = started else {
        panic!("not started: {started:?}");
    };
    assert_eq!(
        started,
        Reply::Screen {
            port: FAKE_SCREEN_PORT,
            width: FAKE_SCREEN_SIZE.0,
            height: FAKE_SCREEN_SIZE.1,
            hold,
        }
    );
    let paired = ask(
        2,
        Ask::ScreenPair {
            hold,
            pin: "0427".to_owned(),
            attempt: 7,
        },
    )
    .await;
    assert_eq!(paired, Reply::Done);
    assert_eq!(ask(3, Ask::ScreenStop { hold }).await, Reply::Done);
    let calls = backend.calls();
    assert_eq!(
        calls[calls.len() - 3..],
        [
            ScreenCall::Start,
            ScreenCall::Pair(ScreenPairing {
                pin: "0427".to_owned(),
                attempt: 7,
                device: Phone::known(1).id,
                label: Phone::known(1).label,
                addrs: Phone::known(1).addrs,
            }),
            ScreenCall::Stop,
        ]
    );
}

/// A stopped session open on the phone hears that it was closed: its log
/// went on without a worker.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn an_open_session_hears_it_was_closed() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["config", "user.name", "t"],
        &["config", "user.email", "t@example.com"],
        &["commit", "--quiet", "--allow-empty", "-m", "one"],
    ] {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let (host, peers, _seen) = start_daemon(&root).await;
    let (engine, mut updates) = start(
        &dir.path().join("phone"),
        MemDialer {
            host,
            peers,
            up: Arc::new(AtomicBool::new(true)),
        },
    );
    engine.add_host("desk".to_owned(), 0);
    linked(&mut updates, host).await;
    let new = NewSession {
        session: testkit::new_session(),
        agent: "echo".to_owned(),
        place: Place::Worktree {
            repo: repo.to_str().unwrap().to_owned(),
            base: None,
        },
        mode: None,
        prompt: text("hello"),
        prompt_id: PromptId([1; 16]),
        shell: None,
    };
    let id = match answer(&engine, &mut updates, host, 1, Ask::Create(new)).await {
        Reply::Created { session } => session,
        other => panic!("{other:?}"),
    };
    engine.open(host, id);
    session(&mut updates, says("echo: hello")).await;
    let shutdown = Ask::Command {
        session: id,
        command: SessionCommand::Shutdown,
    };
    answer(&engine, &mut updates, host, 2, shutdown).await;
    // Only once the host saw its worker go.
    until(&mut updates, |u| match u {
        Update::Sessions { upserted, .. } => upserted
            .iter()
            .any(|s| s.id == id && s.liveness == Liveness::Dead)
            .then_some(()),
        _ => None,
    })
    .await;

    let look = Ask::Discard {
        session: id,
        accept: None,
    };
    let risk = match answer(&engine, &mut updates, host, 3, look).await {
        Reply::AtRisk(risk) => risk,
        other => panic!("{other:?}"),
    };
    let accept = Ask::Discard {
        session: id,
        accept: Some(risk.token),
    };
    let discarded = answer(&engine, &mut updates, host, 4, accept).await;
    assert_eq!(discarded, Reply::Discarded { kept: None });
    let closed = session(&mut updates, |o| {
        o.phase == Phase::Settled && o.view.state.contains_key(&StateKey::Closed)
    })
    .await;
    assert_eq!(
        closed.view.state.get(&StateKey::Closed),
        Some(&StateField::Closed(Closed::Discarded { kept: None }))
    );
}

/// A run the phone asked for: it hears of it, of each member's progress,
/// and its members' rows say their run.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn the_phone_follows_a_run() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["config", "user.name", "t"],
        &["config", "user.email", "t@example.com"],
        &["commit", "--quiet", "--allow-empty", "-m", "one"],
    ] {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let (host, peers, _seen) = start_daemon(&root).await;
    let (engine, mut updates) = start(
        &dir.path().join("phone"),
        MemDialer {
            host,
            peers,
            up: Arc::new(AtomicBool::new(true)),
        },
    );
    engine.add_host("desk".to_owned(), 0);
    linked(&mut updates, host).await;
    let run = RunId([7; 16]);
    let new = NewRun {
        run,
        agents: vec![RunAgent {
            agent: "echo".to_owned(),
            count: 2,
            mode: None,
        }],
        repo: repo.to_str().unwrap().to_owned(),
        base: None,
        prompt: text("hello"),
    };
    let asked = match answer(&engine, &mut updates, host, 1, Ask::CreateRun(new)).await {
        Reply::Run(asked) => asked,
        other => panic!("{other:?}"),
    };
    let prompted = until(&mut updates, |u| match u {
        Update::Runs { upserted, .. } => upserted
            .iter()
            .find(|r| r.run == run && r.members.iter().all(|m| m.stage == Stage::Prompted))
            .cloned(),
        _ => None,
    })
    .await;
    assert_eq!(prompted.base, asked.base);
    let member = prompted.members[1].session;
    let row = until(&mut updates, |u| match u {
        Update::Sessions { upserted, .. } => upserted.iter().find(|s| s.id == member).cloned(),
        _ => None,
    })
    .await;
    assert_eq!(row.run, Some(RunMember { run, ordinal: 1 }));
}

/// Asks `host` and waits for its answer.
async fn answer(
    engine: &Engine,
    updates: &mut Updates,
    host: DeviceId,
    ticket: u64,
    ask: Ask,
) -> Reply {
    engine.ask(host, ticket, ask);
    until(updates, |u| match u {
        Update::Answer { ticket: t, reply } if *t == ticket => Some(reply.clone()),
        _ => None,
    })
    .await
}
