//! The phone's engine against a host scripted on in-memory links:
//!
//! - It keeps a host's approvals while the link to it is down, and takes
//!   the host's word on them when it is back (design §6): a link that
//!   drops and returns neither loses an approval nor shows it twice.
//! - While the app is away, every link is checked at the away pace, the
//!   links made meanwhile included.

use std::future::Future;
use std::time::Duration;

use core_ports::{Channel, CloseReason, Duplex as _, Transport as _};
use core_schema::codec;
use core_schema::control::{Control, Notice, PeerWelcome, PendingApproval};
use core_schema::event::{ApprovalContext, ApprovalKind, ApprovalOption};
use core_schema::ids::{DeviceId, FenceEpoch, RequestId, SessionId, UnixMillis};
use mobile_ffi::engine::{AWAY_PACE, DialFailure, Dialer, Engine, Update};
use store_sqlite::{Mirror, PhoneHosts};
use testkit::{MemLinkStream, MemTransport};
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(10);
const HOST: DeviceId = DeviceId::from_static("desk");
const PHONE: DeviceId = DeviceId::from_static("phone");

/// Hands the host's end of every link dialed to the test.
struct Scripted(mpsc::UnboundedSender<MemTransport>);

impl Dialer for Scripted {
    type Link = MemTransport;

    fn dial(&self, _: &str) -> impl Future<Output = Result<MemTransport, DialFailure>> + Send {
        let (host, phone) = MemTransport::pair(HOST, PHONE);
        let _ = self.0.send(host);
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
    let mut ch0 = link.take(Channel::Control).unwrap();
    for notice in [
        Notice::Welcome(PeerWelcome {
            device_id: HOST,
            label: "desk".to_owned(),
            you: PHONE,
            hosts: Vec::new(),
            desktop: false,
        }),
        Notice::Approvals(approvals),
    ] {
        ch0.send(codec::encode(&Control::Notice(notice)))
            .await
            .unwrap();
    }
    ch0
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
    let hosts = PhoneHosts::open(&dir.join("hosts.db")).unwrap();
    let mirror = Mirror::open(&dir.join("mirror.db"), &core_schema::SCHEMA_HASH).unwrap();
    let (links, dialed) = mpsc::unbounded_channel();
    let (tx, updates) = mpsc::unbounded_channel();
    let engine = Engine::start(Scripted(links), hosts, mirror, move |u| {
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
