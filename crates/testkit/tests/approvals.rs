//! Approvals reach every device, and the first decision wins (design §6,
//! P6 acceptance): cockpitd in this process, a real worker whose agent
//! asks, two phones on in-memory links, pushes into a fake relay. A phone
//! that leaves the Tailnet loses its push registration.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::time::Duration;

use cockpitd::daemon::{self, Report, Settings};
use core_ports::{Channel, Duplex as _, PushPriority, Transport as _};
use core_schema::codec;
use core_schema::control::{
    Control, KnownPeer, Notice, PeerRole, PendingApproval, PushMessage, PushRegistration, Reply,
    Request,
};
use core_schema::event::Decision;
use core_schema::ids::DeviceId;
use ipc_local::LocalIpc;
use support::{Client, Logs, WAIT, fake, session, start_worker};
use testkit::{MemLinkStream, MemPushSink, MemTransport};

/// A phone connected to the host over Ch0.
struct Phone {
    device: DeviceId,
    push_secret: [u8; 32],
    kid: [u8; 8],
    ch0: MemLinkStream,
    /// Holds the link open.
    _link: MemTransport,
    next: u32,
    /// Notices that arrived while waiting for something else.
    notices: Vec<Notice>,
}

impl Phone {
    /// The phone as the Tailnet knows it.
    fn known(n: u8) -> KnownPeer {
        KnownPeer {
            id: DeviceId::new(&format!("phone{n}")).unwrap(),
            label: format!("phone {n}"),
            addrs: vec![format!("100.64.0.{n}")],
            role: PeerRole::Client,
        }
    }

    /// Links to the host and takes its welcome.
    async fn connect(n: u8, host: DeviceId, peers: &daemon::Handle) -> Self {
        let device = Self::known(n).id;
        let (mine, theirs) = MemTransport::pair(host, device);
        peers.serve(mine, Self::known(n));
        let mut ch0 = theirs.take(Channel::Control).unwrap();
        let first = tokio::time::timeout(WAIT, ch0.recv()).await.unwrap();
        let first: Control = codec::decode(&first.unwrap().unwrap()).unwrap();
        let Control::Notice(Notice::Welcome(welcome)) = first else {
            panic!("the first frame is {first:?}");
        };
        assert_eq!(welcome.device_id, host);
        Self {
            device,
            push_secret: [n.wrapping_add(100); 32],
            kid: [n; 8],
            ch0,
            _link: theirs,
            next: 0,
            notices: Vec::new(),
        }
    }

    async fn frame(&mut self) -> Control {
        let frame = tokio::time::timeout(WAIT, self.ch0.recv())
            .await
            .expect("the host went quiet")
            .unwrap()
            .expect("the host closed Ch0");
        codec::decode(&frame).unwrap()
    }

    async fn send(&mut self, body: Request) -> u32 {
        self.next += 1;
        let frame = Control::Request {
            id: self.next,
            body,
        };
        self.ch0.send(codec::encode(&frame)).await.unwrap();
        self.next
    }

    async fn reply(&mut self, id: u32) -> Reply {
        loop {
            match self.frame().await {
                Control::Reply { id: got, body } if got == id => return body,
                Control::Notice(notice) => self.notices.push(notice),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    async fn notice<T>(&mut self, mut pick: impl FnMut(&Notice) -> Option<T>) -> T {
        if let Some(i) = self.notices.iter().position(|n| pick(n).is_some()) {
            return pick(&self.notices.remove(i)).unwrap();
        }
        loop {
            match self.frame().await {
                Control::Notice(notice) => match pick(&notice) {
                    Some(found) => return found,
                    None => self.notices.push(notice),
                },
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    async fn register(&mut self, token: &str) {
        let registration = PushRegistration {
            token: token.to_owned(),
            push_key: push_seal::public_key(&self.push_secret),
            kid: self.kid,
        };
        let id = self.send(Request::RegisterPush(registration)).await;
        assert_eq!(self.reply(id).await, Reply::Registered);
    }

    fn open(&self, ct: &[u8]) -> PushMessage {
        push_seal::open(&self.push_secret, &self.kid, ct).unwrap()
    }
}

fn approval(notice: &Notice) -> Option<PendingApproval> {
    match notice {
        Notice::Approval(a) => Some(a.clone()),
        _ => None,
    }
}

/// Waits until the fake relay has seen `n` pushes.
async fn pushes(sink: &MemPushSink, n: usize) -> Vec<core_ports::SealedPush> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let sent = sink.sent();
        if sent.len() >= n {
            return sent;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} pushes of {n}",
            sent.len()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

type Reports = tokio::sync::mpsc::UnboundedReceiver<Report>;

/// cockpitd on `root`, running: its ID, where peers go, its fake relay and
/// what it reports.
async fn start(root: &std::path::Path) -> (DeviceId, daemon::Handle, MemPushSink, Reports) {
    let sink = MemPushSink::default();
    let (reports, seen) = tokio::sync::mpsc::unbounded_channel();
    let daemon = daemon::open(
        LocalIpc,
        sink.clone(),
        Settings {
            host: DeviceId::from_static("host1"),
            root: root.to_owned(),
            scan_every: Duration::from_millis(200),
            worker: support::bin("acp-worker"),
        },
        reports,
    )
    .await
    .unwrap();
    let host = daemon.host();
    let peers = daemon.peers();
    tokio::spawn(daemon.run());
    (host, peers, sink, seen)
}

/// The tokens `host_push.db` keeps, once they are `expected`.
async fn registered(root: &std::path::Path, expected: &[&str]) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let left: Vec<String> = store_sqlite::HostPush::open(&store_sqlite::StoreRoot::new(root))
            .unwrap()
            .registrations()
            .unwrap()
            .into_iter()
            .map(|r| r.token)
            .collect();
        if left == expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "registrations: {left:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The push service drops b's token: the registration goes with it.
async fn token_invalidated(
    sink: &MemPushSink,
    client: &mut Client,
    root: &std::path::Path,
    request_id: core_schema::ids::RequestId,
) {
    sink.invalidate("token-b");
    client.prompt(2).await;
    let (second, _) = client.asked().await;
    assert_ne!(second, request_id);
    pushes(sink, 5).await;
    registered(root, &["token-a"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn one_decision_wins_and_the_other_device_lets_go() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let (host, peers, sink, mut seen) = start(root).await;
    let roster = |phones: &[u8]| {
        peers.roster(
            phones.iter().map(|n| Phone::known(*n)).collect(),
            std::collections::BTreeMap::new(),
        );
    };
    roster(&[1, 2]);

    let mut a = Phone::connect(1, host, &peers).await;
    let mut b = Phone::connect(2, host, &peers).await;
    a.register("token-a").await;
    b.register("token-b").await;

    let s = session(7);
    let _worker = start_worker(root, cwd.path(), s, &fake("v2", "ask"));
    let mut client = Client::connect(root, s).await;
    loop {
        let report = tokio::time::timeout(WAIT, seen.recv())
            .await
            .unwrap()
            .unwrap();
        if report == Report::Live(s) {
            break;
        }
    }

    // Asked: both phones are told, each gets a HIGH push.
    client.prompt(1).await;
    let (request_id, fence_epoch) = client.asked().await;
    let on_a = a.notice(approval).await;
    let on_b = b.notice(approval).await;
    assert_eq!(on_a, on_b);
    assert_eq!(
        (on_a.host, on_a.session, on_a.request_id),
        (host, s, request_id)
    );
    let sent = pushes(&sink, 2).await;
    for phone in [&a, &b] {
        let push = sent.iter().find(|p| p.device == phone.device).unwrap();
        assert_eq!(push.priority, PushPriority::High);
        assert!(push.ttl > Duration::from_mins(9), "{:?}", push.ttl);
        let PushMessage::Approval { approval, ttl_secs } = phone.open(&push.ct) else {
            panic!("not an approval");
        };
        assert_eq!(approval, on_a);
        assert!((540..=600).contains(&ttl_secs), "{ttl_secs}");
    }

    // Both decide at once: exactly one decision takes effect.
    let resolve = |decision: &str| Request::Resolve {
        session: s,
        request_id,
        fence_epoch,
        decision: Decision::Selected(decision.to_owned()),
    };
    let id_a = a.send(resolve("allow")).await;
    let id_b = b.send(resolve("allow")).await;
    let (reply_a, reply_b) = (a.reply(id_a).await, b.reply(id_b).await);
    let mut replies = [reply_a.clone(), reply_b.clone()];
    replies.sort_by_key(|r| format!("{r:?}"));
    assert_eq!(
        replies,
        [Reply::Resolved, Reply::Stale],
        "{reply_a:?} {reply_b:?}"
    );
    let (winner, loser) = if reply_a == Reply::Resolved {
        (&mut a, &mut b)
    } else {
        (&mut b, &mut a)
    };

    // The other device is told to let go, on Ch0 and with a NORMAL push.
    let cancelled = loser
        .notice(|n| match n {
            Notice::Cancel { host, request_id } => Some((*host, *request_id)),
            _ => None,
        })
        .await;
    assert_eq!(cancelled, (host, request_id));
    let sent = pushes(&sink, 3).await;
    let cancel = &sent[2];
    assert_eq!(cancel.device, loser.device);
    assert_eq!(cancel.priority, PushPriority::Normal);
    assert_eq!(
        loser.open(&cancel.ct),
        PushMessage::Cancel { host, request_id }
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(sink.sent().len(), 3, "the winner got a push too");
    assert!(
        !winner
            .notices
            .iter()
            .any(|n| matches!(n, Notice::Cancel { .. })),
        "the winner was told to cancel"
    );

    token_invalidated(&sink, &mut client, root, request_id).await;

    // a leaves the Tailnet: its registration goes too.
    roster(&[]);
    registered(root, &[]).await;
}
