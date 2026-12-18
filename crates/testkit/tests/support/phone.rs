//! A phone linked to a collied running in the test's process, over an
//! in-memory link with all four channels, and the daemon it talks to.

use std::sync::Arc;
use std::time::Duration;

use collied::daemon::{self, Report, Settings};
use collied::front::Front;
use collied::front::vt::Engines;
use core_ports::{Channel, Duplex as _, Transport as _};
use core_schema::codec;
use core_schema::collab::Liveness;
use core_schema::control::HostSession;
use core_schema::control::{Control, KnownPeer, Notice, PeerRole, Reply, Request};
use core_schema::ids::{DeviceId, SessionId, TurnId};
use ipc_local::LocalIpc;
use serde::Serialize;
use serde::de::DeserializeOwned;
use term_herdr::{HcCommand, HerdrRuntime};
use term_vt::GhosttyEngine;
use testkit::{MemLinkStream, MemTransport};

use super::WAIT;

/// The sessions a listing told whole, in its one part.
pub(crate) fn listed_sessions(notice: &Notice) -> Option<Vec<HostSession>> {
    match notice {
        Notice::Sessions {
            part: 0,
            page,
            last: true,
        } => Some(page.clone()),
        _ => None,
    }
}

/// The runs a listing told whole, in its one part.
pub(crate) fn listed_runs(notice: &Notice) -> Option<Vec<core_schema::run::Run>> {
    match notice {
        Notice::Runs {
            part: 0,
            page,
            last: true,
        } => Some(page.clone()),
        _ => None,
    }
}

pub(crate) type Reports = tokio::sync::mpsc::UnboundedReceiver<Report>;

/// collied on `root`, running, with no terminals: its ID, where peers go
/// and what it reports.
pub(crate) async fn start_daemon(root: &std::path::Path) -> (DeviceId, daemon::Handle, Reports) {
    // An hc that is not there: terminals are unavailable, and never the
    // user's own.
    let hc = HcCommand {
        program: root.join("no-hc"),
        ..HcCommand::default()
    };
    start_daemon_with(root, hc, None).await
}

/// collied on `root`, running, its terminals in `hc`, with a remote
/// desktop if `screen` is one.
pub(crate) async fn start_daemon_with(
    root: &std::path::Path,
    hc: HcCommand,
    screen: Option<testkit::FakeScreenBackend>,
) -> (DeviceId, daemon::Handle, Reports) {
    let (host, peers, seen, run) = held_daemon(root, hc, screen).await;
    tokio::spawn(run);
    (host, peers, seen)
}

/// collied's loop, to run.
pub(crate) type Run = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

/// As [`start_daemon_with`], its loop not yet running: what reaches it
/// meanwhile waits for it.
pub(crate) async fn held_daemon(
    root: &std::path::Path,
    hc: HcCommand,
    screen: Option<testkit::FakeScreenBackend>,
) -> (DeviceId, daemon::Handle, Reports, Run) {
    tuned_daemon(root, hc, screen, |_| {}).await
}

/// As [`held_daemon`], its settings first `tune`d.
pub(crate) async fn tuned_daemon(
    root: &std::path::Path,
    hc: HcCommand,
    screen: Option<testkit::FakeScreenBackend>,
    tune: impl FnOnce(&mut Settings),
) -> (DeviceId, daemon::Handle, Reports, Run) {
    let (reports, seen) = tokio::sync::mpsc::unbounded_channel();
    let mut settings = Settings {
        host: DeviceId::from_static("host1"),
        root: root.to_owned(),
        scan_every: Duration::from_millis(200),
        worker: super::bin("acp-worker"),
        launch_timeout: daemon::LAUNCH_TIMEOUT,
    };
    tune(&mut settings);
    let daemon = daemon::open(LocalIpc, settings, reports).await.unwrap();
    let daemon = match screen {
        Some(backend) => daemon.with_screen(collied::screen::Screens::spawn(backend)),
        None => daemon,
    };
    // Companion shells in the same hc, as the service makes them.
    let daemon = daemon.with_shells(Arc::new(collied::shells::RuntimeShells::new(
        HerdrRuntime::new(hc.clone()),
        root.to_string_lossy().into_owned(),
    )));
    let host = daemon.host();
    let engines: Engines = Arc::new(|term, cols, rows| {
        Box::new(GhosttyEngine::new(
            term,
            cols,
            rows,
            term_vt::Config::new(testkit::TERM_PROFILE).capturing(),
        ))
    });
    let front = Front::new(
        LocalIpc,
        store_sqlite::StoreRoot::new(root),
        HerdrRuntime::new(hc),
        engines,
    );
    let peers = daemon.peers().with_front(front.serve());
    (host, peers, seen, Box::pin(daemon.run()))
}

/// `collie.toml` under `root` with the fake agent as `echo`.
pub(crate) fn configure_echo(root: &std::path::Path) {
    let agent = super::bin("fake-acp-agent");
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        root.join("collie.toml"),
        format!(
            "[agents.echo]\ncommand = [{:?}, \"v2\", \"echo\"]\n",
            agent.to_str().unwrap()
        ),
    )
    .unwrap();
}

/// The phone's next news of `session` that `wanted` accepts.
pub(crate) async fn until(
    phone: &mut Phone,
    session: SessionId,
    wanted: impl Fn(&HostSession) -> bool,
) -> HostSession {
    phone
        .notice(|n| match n {
            Notice::Session(s) if s.id == session && wanted(s) => Some(s.clone()),
            _ => None,
        })
        .await
}

pub(crate) fn ended(turn: u32) -> impl Fn(&HostSession) -> bool {
    move |s| s.liveness == Liveness::Live && s.running.is_none() && s.ended == Some(TurnId(turn))
}

/// Waits for `report`.
pub(crate) async fn reported(seen: &mut Reports, report: &Report) {
    loop {
        let next = tokio::time::timeout(WAIT, seen.recv())
            .await
            .expect("collied went quiet")
            .expect("collied stopped");
        if &next == report {
            return;
        }
    }
}

/// One channel of a phone's link, framed in `Up` and `Down`.
pub(crate) struct Stream(MemLinkStream);

impl Stream {
    pub(crate) async fn send(&mut self, frame: &impl Serialize) {
        self.0.send(codec::encode(frame)).await.unwrap();
    }

    /// The next frame `pick` takes; the rest are dropped.
    pub(crate) async fn until<T: DeserializeOwned, U>(
        &mut self,
        mut pick: impl FnMut(T) -> Option<U>,
    ) -> U {
        loop {
            if let Some(found) = pick(self.recv().await) {
                return found;
            }
        }
    }

    pub(crate) async fn recv<T: DeserializeOwned>(&mut self) -> T {
        let frame = tokio::time::timeout(WAIT, self.0.recv())
            .await
            .expect("the host went quiet")
            .unwrap()
            .expect("the host closed the channel");
        codec::decode(&frame).unwrap()
    }
}

/// A phone connected to the host.
pub(crate) struct Phone {
    pub(crate) device: DeviceId,
    ch0: MemLinkStream,
    link: MemTransport,
    next: u32,
    /// Notices that arrived while waiting for something else.
    pub(crate) notices: Vec<Notice>,
}

impl Phone {
    /// The phone as the Tailnet knows it.
    pub(crate) fn known(n: u8) -> KnownPeer {
        KnownPeer {
            id: DeviceId::new(&format!("phone{n}")).unwrap(),
            label: format!("phone {n}"),
            addrs: vec![format!("100.64.0.{n}")],
            role: PeerRole::Client,
        }
    }

    /// Links to the host and takes its welcome.
    pub(crate) async fn connect(n: u8, host: DeviceId, peers: &daemon::Handle) -> Self {
        let device = Self::known(n).id;
        let (mine, theirs) =
            MemTransport::pair(host, device, core_schema::net::LinkKind::ClientHost);
        peers.serve(mine, Self::known(n));
        let ch0 = theirs.take(Channel::Control).unwrap();
        let mut phone = Self {
            device,
            ch0,
            link: theirs,
            next: 0,
            notices: Vec::new(),
        };
        let Control::Notice(Notice::Welcome(welcome)) = phone.frame().await else {
            panic!("the first frame is no welcome");
        };
        assert_eq!(welcome.device_id, host);
        phone
    }

    /// Takes in every notice the host sends within `window`: what a test
    /// says was never sent must have had the time to arrive.
    pub(crate) async fn drain(&mut self, window: Duration) {
        let until = tokio::time::Instant::now() + window;
        while let Ok(frame) = tokio::time::timeout_at(until, self.ch0.recv()).await {
            let frame = frame.unwrap().expect("the host closed Ch0");
            match codec::decode(&frame).unwrap() {
                Control::Notice(notice) => self.keep(notice),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// The link drops.
    pub(crate) fn lose(&self) {
        self.link.lose();
    }

    /// Another channel of the link.
    pub(crate) fn channel(&self, channel: Channel) -> Stream {
        Stream(self.link.take(channel).unwrap())
    }

    pub(crate) async fn frame(&mut self) -> Control {
        let frame = tokio::time::timeout(WAIT, self.ch0.recv())
            .await
            .expect("the host went quiet")
            .unwrap()
            .expect("the host closed Ch0");
        codec::decode(&frame).unwrap()
    }

    pub(crate) async fn send(&mut self, body: Request) -> u32 {
        self.next += 1;
        let frame = Control::Request {
            id: self.next,
            body,
        };
        self.ch0.send(codec::encode(&frame)).await.unwrap();
        self.next
    }

    /// The replies to `ids`, in that order, whichever came first.
    pub(crate) async fn replies<const N: usize>(&mut self, ids: [u32; N]) -> [Reply; N] {
        let mut got: [Option<Reply>; N] = std::array::from_fn(|_| None);
        while got.iter().any(Option::is_none) {
            match self.frame().await {
                Control::Reply { id, body } if ids.contains(&id) => {
                    let at = ids.iter().position(|i| *i == id).unwrap();
                    assert!(got[at].replace(body).is_none(), "two replies to {id}");
                }
                Control::Notice(notice) => self.keep(notice),
                other => panic!("unexpected {other:?}"),
            }
        }
        got.map(Option::unwrap)
    }

    pub(crate) async fn reply(&mut self, id: u32) -> Reply {
        loop {
            match self.frame().await {
                Control::Reply { id: got, body } if got == id => return body,
                Control::Notice(notice) => self.keep(notice),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// Sends a request and waits for its reply.
    pub(crate) async fn ask(&mut self, body: Request) -> Reply {
        let id = self.send(body).await;
        self.reply(id).await
    }

    /// The first notice `pick` takes, kept or new. A session's notice is
    /// its whole state, so a newer one replaces any kept for it: a wait
    /// never wakes on a state the session has since left.
    pub(crate) async fn notice<T>(&mut self, mut pick: impl FnMut(&Notice) -> Option<T>) -> T {
        if let Some(i) = self.notices.iter().position(|n| pick(n).is_some()) {
            return pick(&self.notices.remove(i)).unwrap();
        }
        loop {
            match self.frame().await {
                Control::Notice(notice) => {
                    self.forget_older(&notice);
                    match pick(&notice) {
                        Some(found) => return found,
                        None => self.notices.push(notice),
                    }
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    fn keep(&mut self, notice: Notice) {
        self.forget_older(&notice);
        self.notices.push(notice);
    }

    /// Drops the kept states of the session `notice` tells of.
    fn forget_older(&mut self, notice: &Notice) {
        let id = match notice {
            Notice::Session(s) => s.id,
            Notice::SessionGone(id) => *id,
            _ => return,
        };
        self.notices
            .retain(|n| !matches!(n, Notice::Session(s) if s.id == id));
    }

    /// How the link ended, waiting until it has.
    pub(crate) async fn ended(&self) -> core_ports::LinkEnd {
        tokio::time::timeout(WAIT, self.link.ended())
            .await
            .expect("the link is still up")
    }
}
