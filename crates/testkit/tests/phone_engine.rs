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
//! - A host edit is saved first: one the store will not take changes
//!   nothing, and is answered with why.

use std::collections::{BTreeMap, BTreeSet};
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
    net: Net,
}

/// How the test's network answers: addresses not reached, addresses whose
/// host runs another protocol, and addresses another host answers at.
#[derive(Clone, Default)]
struct Net {
    down: Arc<Mutex<BTreeSet<String>>>,
    newer: Arc<Mutex<BTreeSet<String>>>,
    aliases: Arc<Mutex<BTreeMap<String, String>>>,
}

impl Dialer for Scripted {
    type Link = MemTransport;

    fn dial(
        &self,
        address: &str,
    ) -> impl Future<Output = Result<MemTransport, DialFailure>> + Send {
        if self.net.down.lock().unwrap().contains(address) {
            return std::future::ready(Err(DialFailure::Failed("down".to_owned())));
        }
        if self.net.newer.lock().unwrap().contains(address) {
            return std::future::ready(Err(DialFailure::VersionMismatch {
                peer_build: "9.9.9".to_owned(),
            }));
        }
        let name = self.net.aliases.lock().unwrap().get(address).cloned();
        let (host, phone) = MemTransport::pair(
            DeviceId::new(name.as_deref().unwrap_or(address)).unwrap(),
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

/// The answer to host edit `ticket`, and whether the host was said to be
/// forgotten before it, and how often.
async fn edited(
    updates: &mut mpsc::UnboundedReceiver<Update>,
    ticket: u64,
) -> (Option<String>, usize) {
    tokio::time::timeout(WAIT, async {
        let mut forgotten = 0;
        loop {
            match updates.recv().await.expect("the engine stopped") {
                Update::Edited { ticket: t, error } if t == ticket => return (error, forgotten),
                Update::HostForgotten { .. } => forgotten += 1,
                _ => {}
            }
        }
    })
    .await
    .expect("the edit was not answered")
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
    start_engine(
        dir,
        Net {
            newer,
            ..Net::default()
        },
    )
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
    start_engine(
        dir,
        Net {
            down,
            ..Net::default()
        },
    )
}

fn start_engine(
    dir: &std::path::Path,
    net: Net,
) -> (
    Engine,
    mpsc::UnboundedReceiver<MemTransport>,
    mpsc::UnboundedReceiver<Update>,
) {
    let hosts = PhoneHosts::open(&dir.join("hosts.db")).unwrap();
    let mirror = Mirror::open(&dir.join("mirror.db")).unwrap();
    let (links, dialed) = mpsc::unbounded_channel();
    let (tx, updates) = mpsc::unbounded_channel();
    let engine = Engine::start(Scripted { links, net }, hosts, mirror, move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    engine.add_host("desk".to_owned(), 0);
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

    // The link drops and the engine dials again: both approvals still
    // wait on the host as far as the phone knows.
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
    // again at once. The phone says so.
    engine.forget_host(DeviceId::from_static("lab"), 1);
    let (refused, forgotten) = edited(&mut updates, 1).await;
    assert!(refused.is_some() && forgotten == 0, "{refused:?}");
    // old, unreached, is forgotten.
    engine.forget_host(DeviceId::from_static("old"), 0);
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
        engine.forget_host(DeviceId::from_static(id), 0);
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

/// An address the user added that reaches a host already linked is that
/// host's: forgotten with it, and never dialled again.
#[tokio::test]
async fn an_alias_of_a_linked_host_goes_when_the_host_is_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let net = Net::default();
    net.aliases
        .lock()
        .unwrap()
        .insert("10.0.0.5".to_owned(), "desk".to_owned());
    let (engine, mut dialed, mut updates) = start_engine(dir.path(), net);
    let desk = next_link(&mut dialed).await;
    let _desk_ch0 = host_says(&desk, Vec::new()).await;
    hosts_until(&mut updates, |h| linked(h) == [("desk".to_owned(), true)]).await;
    engine.add_host("10.0.0.5".to_owned(), 0);
    // Reached, it answers as desk, already linked: no second card.
    let _alias = next_link(&mut dialed).await;
    tokio::time::timeout(WAIT, async {
        loop {
            if let Update::Hosts { unreached, .. } = updates.recv().await.unwrap()
                && unreached.is_empty()
            {
                return;
            }
        }
    })
    .await
    .expect("the alias stayed a card of its own");
    engine.forget_host(HOST, 0);
    hosts_until(&mut updates, <[HostState]>::is_empty).await;
    let stored = PhoneHosts::open(&dir.path().join("hosts.db")).unwrap();
    assert_eq!(stored.seeds().unwrap(), Vec::<String>::new());
    // Nothing dials it again.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        dialed.try_recv().is_err(),
        "a forgotten address was dialled"
    );
    drop(engine);
}

/// Where each address the user added leads is kept across restarts: a
/// host the Tailnet names, not reached now, is one card saying why, and
/// its address is not listed beside it.
#[tokio::test]
async fn after_a_restart_a_host_is_still_shown_once() {
    let dir = tempfile::tempdir().unwrap();
    let newer: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    {
        let (engine, mut dialed, mut updates) = engine_newer(dir.path(), newer.clone());
        let desk = next_link(&mut dialed).await;
        let _desk_ch0 = host_knows(&desk, vec![peer("lab")], Vec::new()).await;
        let lab = next_link(&mut dialed).await;
        // lab's word comes last: the Tailnet's hosts are desk.
        let _lab_ch0 = host_knows(&lab, vec![peer("desk")], Vec::new()).await;
        let both = [("desk", true), ("lab", true)].map(|(id, l)| (id.to_owned(), l));
        hosts_until(&mut updates, |h| linked(h) == both).await;
        drop(engine);
    }
    newer.lock().unwrap().insert("desk".to_owned());
    let (engine, _dialed, mut updates) = engine_newer(dir.path(), newer);
    tokio::time::timeout(WAIT, async {
        loop {
            if let Update::Hosts {
                hosts, unreached, ..
            } = updates.recv().await.unwrap()
                && let Some(desk) = hosts.iter().find(|h| h.id == HOST)
                && matches!(desk.problem, Some(DialFailure::VersionMismatch { .. }))
            {
                assert_eq!(unreached, [], "the address is listed beside its host");
                return;
            }
        }
    })
    .await
    .expect("desk never said why");
    drop(engine);
}

#[tokio::test]
async fn the_last_linked_host_can_be_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, mut dialed, mut updates) = engine(dir.path());
    let desk = next_link(&mut dialed).await;
    let _ch0 = host_says(&desk, Vec::new()).await;
    hosts_until(&mut updates, |h| linked(h) == [("desk".to_owned(), true)]).await;
    engine.forget_host(HOST, 4);
    // Said once, and before the answer.
    assert_eq!(edited(&mut updates, 4).await, (None, 1));
    hosts_until(&mut updates, <[HostState]>::is_empty).await;
    assert_eq!(
        desk.ended().await,
        core_ports::LinkEnd::ClosedByPeer(CloseReason::Normal)
    );
    // Nothing is dialed again.
    let again = tokio::time::timeout(Duration::from_millis(500), dialed.recv()).await;
    assert!(again.is_err(), "dialed again");
}

/// The store will not take a write: an address added or forgotten
/// changes nothing, and the answer says why.
#[tokio::test]
async fn a_host_edit_the_store_will_not_take_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    {
        let (engine, _dialed, mut updates) = engine(dir.path());
        assert_eq!(edited(&mut updates, 0).await, (None, 0));
        drop(engine);
    }
    let db = dir.path().join("hosts.db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_add BEFORE INSERT ON seed BEGIN SELECT RAISE(FAIL, 'full'); END;
             CREATE TRIGGER no_forget BEFORE DELETE ON seed BEGIN SELECT RAISE(FAIL, 'full'); END;",
        )
        .unwrap();

    let (engine, _dialed, mut updates) = start_engine(dir.path(), Net::default());
    // Adding desk again, as the start does, is no change and no error.
    assert_eq!(edited(&mut updates, 0).await, (None, 0));

    engine.add_host("lab".to_owned(), 5);
    let (error, _) = edited(&mut updates, 5).await;
    assert!(
        error.is_some_and(|e| e.contains("full")),
        "a write the store refused was taken"
    );
    engine.forget_address("desk".to_owned(), 6);
    let (error, _) = edited(&mut updates, 6).await;
    assert!(
        error.is_some_and(|e| e.contains("full")),
        "a write the store refused was taken"
    );
    // Every card shown since has desk, and none lab.
    tokio::time::sleep(Duration::from_millis(200)).await;
    while let Ok(update) = updates.try_recv() {
        if let Update::Hosts {
            hosts, unreached, ..
        } = update
        {
            let shown: Vec<String> = (hosts.iter().map(|h| h.id.to_string()))
                .chain(unreached.into_iter().map(|u| u.address))
                .collect();
            assert!(
                shown.contains(&"desk".to_owned()) && !shown.contains(&"lab".to_owned()),
                "the hosts shown changed: {shown:?}"
            );
        }
    }
    let stored = PhoneHosts::open(&db).unwrap();
    assert_eq!(stored.seeds().unwrap(), ["desk"]);
    drop(engine);
}
