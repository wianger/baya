//! The phone's engine against a host scripted on in-memory links:
//!
//! - It keeps a host's approvals while the link to it is down, and takes
//!   the host's word on them when it is back (design §6): a link that
//!   drops and returns neither loses an approval nor shows it twice.
//! - While the app is away, every link is checked at the away pace, the
//!   links made meanwhile included.
//! - A host forgotten leaves nothing behind, and comes back only when a
//!   host says it is on the Tailnet; a linked one is kept while another
//!   host is linked too.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_ports::{Channel, CloseReason, Duplex as _, Transport as _};
use core_schema::codec;
use core_schema::control::{Control, KnownPeer, Notice, PeerRole, PeerWelcome, PendingApproval};
use core_schema::event::{ApprovalContext, ApprovalKind, ApprovalOption};
use core_schema::ids::{DeviceId, FenceEpoch, RequestId, SessionId, UnixMillis};
use mobile_ffi::engine::{AWAY_PACE, DialFailure, Dialer, Engine, HostState, Update};
use store_sqlite::{Mirror, PhoneHosts};
use testkit::{MemLinkStream, MemTransport};
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(10);
const HOST: DeviceId = DeviceId::from_static("desk");
const PHONE: DeviceId = DeviceId::from_static("phone");

/// Hands the host's end of every link dialed to the test. The host at an
/// address is named after it (`desk` is [`HOST`]); an address in `down`
/// is not reached, nor one in `newer`, which runs a build that speaks
/// another protocol.
struct Scripted {
    links: mpsc::UnboundedSender<MemTransport>,
    down: Arc<Mutex<BTreeSet<String>>>,
    newer: Arc<Mutex<BTreeSet<String>>>,
}

impl Dialer for Scripted {
    type Link = MemTransport;

    fn dial(
        &self,
        address: &str,
    ) -> impl Future<Output = Result<MemTransport, DialFailure>> + Send {
        if self.down.lock().unwrap().contains(address) {
            return std::future::ready(Err(DialFailure::Failed("down".to_owned())));
        }
        if self.newer.lock().unwrap().contains(address) {
            return std::future::ready(Err(DialFailure::VersionMismatch {
                peer_build: "9.9.9".to_owned(),
            }));
        }
        let (host, phone) = MemTransport::pair(
            DeviceId::new(address).unwrap(),
            PHONE,
            core_schema::net::LinkKind::ClientHost,
        );
        let _ = self.links.send(host);
        std::future::ready(Ok(phone))
    }
}

fn approval(n: u8) -> PendingApproval {
    PendingApproval {
        host: HOST,
        session: SessionId([n; 16]),
        request_id: RequestId([n; 16]),
        fence_epoch: FenceEpoch(1),
        context: ApprovalContext {
            tool_call: None,
            command: None,
            title: format!("approval {n}"),
            summary: None,
            options: vec![ApprovalOption {
                id: "allow".to_owned(),
                label: "Allow".to_owned(),
                kind: ApprovalKind::AllowOnce,
            }],
            expires_at: UnixMillis(u64::MAX / 2),
        },
    }
}

/// The host's side of a link: welcomes the phone, then tells it what
/// waits. Ch0 stays open while the stream returned is kept.
async fn host_says(link: &MemTransport, approvals: Vec<PendingApproval>) -> MemLinkStream {
    host_knows(link, Vec::new(), approvals).await
}

/// [`host_says`], the host naming the other hosts `others` of the Tailnet.
async fn host_knows(
    link: &MemTransport,
    others: Vec<KnownPeer>,
    approvals: Vec<PendingApproval>,
) -> MemLinkStream {
    let mut ch0 = link.take(Channel::Control).unwrap();
    for notice in [welcome(link.remote(), others), Notice::Approvals(approvals)] {
        ch0.send(codec::encode(&Control::Notice(notice)))
            .await
            .unwrap();
    }
    ch0
}

fn welcome(host: DeviceId, others: Vec<KnownPeer>) -> Notice {
    Notice::Welcome(PeerWelcome {
        device_id: host,
        label: host.to_string(),
        you: PHONE,
        hosts: others,
        desktop: false,
    })
}

/// A host of the Tailnet at the address named as it is.
fn peer(name: &'static str) -> KnownPeer {
    KnownPeer {
        id: DeviceId::from_static(name),
        label: name.to_owned(),
        addrs: vec![name.to_owned()],
        role: PeerRole::Host,
    }
}

/// The next hosts update `like` takes.
async fn hosts_until(
    updates: &mut mpsc::UnboundedReceiver<Update>,
    like: impl Fn(&[HostState]) -> bool,
) -> Vec<HostState> {
    tokio::time::timeout(WAIT, async {
        loop {
            if let Update::Hosts { hosts, .. } = updates.recv().await.expect("the engine stopped")
                && like(&hosts)
            {
                return hosts;
            }
        }
    })
    .await
    .expect("no such hosts update")
}

/// `(id, linked)` of each host, in order.
fn linked(hosts: &[HostState]) -> Vec<(String, bool)> {
    hosts.iter().map(|h| (h.id.to_string(), h.linked)).collect()
}

/// The request IDs of the next approvals update.
async fn approvals(updates: &mut mpsc::UnboundedReceiver<Update>) -> Vec<RequestId> {
    tokio::time::timeout(WAIT, async {
        loop {
            match updates.recv().await.expect("the engine stopped") {
                Update::Approvals(all) => return all.iter().map(|a| a.request_id).collect(),
                Update::Hosts { hosts, .. } if hosts.iter().any(|h| !h.linked) => {
                    panic!("the host went unlinked before its approvals were told")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("no approvals update")
}

/// No approvals update for a while.
async fn approvals_unchanged(updates: &mut mpsc::UnboundedReceiver<Update>) {
    let quiet = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            if let Update::Approvals(all) = updates.recv().await.expect("the engine stopped") {
                return all;
            }
        }
    })
    .await;
    assert!(quiet.is_err(), "approvals changed with the link: {quiet:?}");
}

/// An engine following `desk`; the host's end of each link comes out of
/// the receiver.
fn engine(
    dir: &std::path::Path,
) -> (
    Engine,
    mpsc::UnboundedReceiver<MemTransport>,
    mpsc::UnboundedReceiver<Update>,
) {
    engine_with(dir, Arc::default())
}

/// [`engine_with`], the addresses in `newer` running another protocol.
fn engine_newer(
    dir: &std::path::Path,
    newer: Arc<Mutex<BTreeSet<String>>>,
) -> (
    Engine,
    mpsc::UnboundedReceiver<MemTransport>,
    mpsc::UnboundedReceiver<Update>,
) {
    start_engine(dir, Arc::default(), newer)
}

/// [`engine`], the addresses in `down` not reached.
fn engine_with(
    dir: &std::path::Path,
    down: Arc<Mutex<BTreeSet<String>>>,
) -> (
    Engine,
    mpsc::UnboundedReceiver<MemTransport>,
    mpsc::UnboundedReceiver<Update>,
) {
    start_engine(dir, down, Arc::default())
}

fn start_engine(
    dir: &std::path::Path,
    down: Arc<Mutex<BTreeSet<String>>>,
    newer: Arc<Mutex<BTreeSet<String>>>,
) -> (
    Engine,
    mpsc::UnboundedReceiver<MemTransport>,
    mpsc::UnboundedReceiver<Update>,
) {
    let hosts = PhoneHosts::open(&dir.join("hosts.db")).unwrap();
    let mirror = Mirror::open(&dir.join("mirror.db")).unwrap();
    let (links, dialed) = mpsc::unbounded_channel();
    let (tx, updates) = mpsc::unbounded_channel();
    let engine = Engine::start(Scripted { links, down, newer }, hosts, mirror, move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    engine.add_host("desk".to_owned());
    (engine, dialed, updates)
}

async fn next_link(dialed: &mut mpsc::UnboundedReceiver<MemTransport>) -> MemTransport {
    tokio::time::timeout(WAIT, dialed.recv())
        .await
        .expect("no dial")
        .expect("the engine stopped")
}

/// Waits until `link` was paced at `every`.
async fn paced(link: &MemTransport, every: Option<Duration>) {
    tokio::time::timeout(WAIT, async {
        while link.paced() != every {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("paced {:?}, not {every:?}", link.paced()));
}

#[tokio::test]
async fn links_are_checked_less_often_while_the_app_is_away() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, mut dialed, _updates) = engine(dir.path());
    let first = next_link(&mut dialed).await;
    let _ch0 = host_says(&first, Vec::new()).await;
    assert_eq!(first.paced(), None);

    engine.set_away(true);
    paced(&first, Some(AWAY_PACE)).await;

    // A link made while away is paced from the start.
    first.close(CloseReason::Normal);
    let second = next_link(&mut dialed).await;
    let _ch0 = host_says(&second, Vec::new()).await;
    paced(&second, Some(AWAY_PACE)).await;

    engine.set_away(false);
    paced(&second, None).await;
}

#[tokio::test]
async fn approvals_outlive_a_dropped_link_and_follow_the_host_after() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, mut dialed, mut updates) = engine(dir.path());

    let first = next_link(&mut dialed).await;
    let _ch0 = host_says(&first, vec![approval(1), approval(2)]).await;
    let both = vec![approval(1).request_id, approval(2).request_id];
    assert_eq!(approvals(&mut updates).await, both);

    // The link drops and the engine dials again at once: both approvals
    // still wait on the host as far as the phone knows.
    first.close(CloseReason::Normal);
    let second = next_link(&mut dialed).await;
    approvals_unchanged(&mut updates).await;

    // The host says only the second still waits.
    let _ch0 = host_says(&second, vec![approval(2)]).await;
    assert_eq!(approvals(&mut updates).await, [approval(2).request_id]);
    drop(engine);
}

#[tokio::test]
async fn a_forgotten_host_leaves_nothing_and_comes_back_only_with_the_tailnets_word() {
    let dir = tempfile::tempdir().unwrap();
    let down: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    down.lock().unwrap().insert("old".to_owned());
    let (engine, mut dialed, mut updates) = engine_with(dir.path(), down.clone());
    let stored = || {
        let hosts = PhoneHosts::open(&dir.path().join("hosts.db")).unwrap();
        let ids: Vec<String> = hosts
            .hosts()
            .unwrap()
            .iter()
            .map(|p| p.id.to_string())
            .collect();
        (ids, hosts.seeds().unwrap())
    };

    // desk says the Tailnet also has old, which is not reached, and lab.
    let desk = next_link(&mut dialed).await;
    let mut desk_ch0 = host_knows(&desk, vec![peer("old"), peer("lab")], vec![approval(1)]).await;
    let lab = next_link(&mut dialed).await;
    // Each host names the others, as the Tailnet has them.
    let _lab_ch0 = host_knows(&lab, vec![peer("desk"), peer("old")], Vec::new()).await;
    let all = [("desk", true), ("lab", true), ("old", false)].map(|(id, l)| (id.to_owned(), l));
    hosts_until(&mut updates, |h| linked(h) == all).await;

    // A linked host is kept while another is linked: desk would name it
    // again at once.
    engine.forget_host(DeviceId::from_static("lab"));
    // old, unreached, is forgotten.
    engine.forget_host(DeviceId::from_static("old"));
    let kept = [("desk", true), ("lab", true)].map(|(id, l)| (id.to_owned(), l));
    hosts_until(&mut updates, |h| linked(h) == kept).await;
    assert_eq!(stored().0, ["desk", "lab"]);

    // The Tailnet says it is there: it is back.
    desk_ch0
        .send(codec::encode(&Control::Notice(welcome(
            HOST,
            vec![peer("old"), peer("lab")],
        ))))
        .await
        .unwrap();
    hosts_until(&mut updates, |h| linked(h) == all).await;

    // desk goes off the network with an approval waiting, and the Tailnet
    // still lists lab and old: none is linked, and each is forgotten whole.
    down.lock().unwrap().insert("desk".to_owned());
    down.lock().unwrap().insert("lab".to_owned());
    lab.close(CloseReason::Normal);
    desk.close(CloseReason::Normal);
    hosts_until(&mut updates, |h| h.iter().all(|h| !h.linked)).await;
    for id in ["lab", "old", "desk"] {
        engine.forget_host(DeviceId::from_static(id));
    }
    hosts_until(&mut updates, <[HostState]>::is_empty).await;
    assert_eq!(stored(), (Vec::new(), Vec::new()));
    tokio::time::timeout(WAIT, async {
        loop {
            if let Update::Approvals(all) = updates.recv().await.unwrap()
                && all.is_empty()
            {
                return;
            }
        }
    })
    .await
    .expect("its approval stayed");
    drop(engine);
}

/// A host reached through an address the user added is shown as itself
/// from then on: when it runs a build that speaks another protocol, its
/// own card says so, and the address is not listed beside it.
#[tokio::test]
async fn a_host_that_moved_to_another_protocol_is_shown_once_with_why() {
    let dir = tempfile::tempdir().unwrap();
    let newer: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    let (engine, mut dialed, mut updates) = engine_newer(dir.path(), newer.clone());
    let desk = next_link(&mut dialed).await;
    let _desk_ch0 = host_says(&desk, Vec::new()).await;
    hosts_until(&mut updates, |h| linked(h) == [("desk".to_owned(), true)]).await;

    newer.lock().unwrap().insert("desk".to_owned());
    desk.close(CloseReason::Normal);
    tokio::time::timeout(WAIT, async {
        loop {
            if let Update::Hosts {
                hosts, unreached, ..
            } = updates.recv().await.unwrap()
                && let [only] = &hosts[..]
                && !only.linked
                && matches!(only.problem, Some(DialFailure::VersionMismatch { .. }))
            {
                assert_eq!(unreached, [], "the address is listed beside its host");
                return;
            }
        }
    })
    .await
    .expect("the host never said why");
    drop(engine);
}

#[tokio::test]
async fn the_last_linked_host_can_be_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, mut dialed, mut updates) = engine(dir.path());
    let desk = next_link(&mut dialed).await;
    let _ch0 = host_says(&desk, Vec::new()).await;
    hosts_until(&mut updates, |h| linked(h) == [("desk".to_owned(), true)]).await;
    engine.forget_host(HOST);
    hosts_until(&mut updates, <[HostState]>::is_empty).await;
    assert_eq!(
        desk.ended().await,
        core_ports::LinkEnd::ClosedByPeer(CloseReason::Normal)
    );
    // Nothing is dialed again.
    let again = tokio::time::timeout(Duration::from_millis(500), dialed.recv()).await;
    assert!(again.is_err(), "dialed again");
}
