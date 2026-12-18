//! The remote desktop over Ch0 (design §8, P8 acceptance): one device
//! holds it, pairing goes through the host, and the stream ends when its
//! holder's link drops. collied in this process,
//! a fake streamer, phones on in-memory links.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::time::Duration;

use std::collections::BTreeMap;

use core_ports::ScreenPairing;
use core_schema::control::{PathKind, Refused, Reply, Request};
use core_schema::ids::DeviceId;
use support::phone::{Phone, start_daemon_with};
use term_herdr::HcCommand;
use testkit::{FAKE_SCREEN_PORT, FAKE_SCREEN_SIZE, FakeScreenBackend, ScreenCall};

const START: Request = Request::ScreenStart;

/// Phones `ns`, each reached as `path`.
fn paths(ns: &[u8], path: &PathKind) -> BTreeMap<DeviceId, PathKind> {
    ns.iter()
        .map(|&n| (Phone::known(n).id, path.clone()))
        .collect()
}

/// The hold a start gave.
fn hold(reply: &Reply) -> u64 {
    match reply {
        Reply::Screen { hold, .. } => *hold,
        other => panic!("not started: {other:?}"),
    }
}

fn no_hc(root: &std::path::Path) -> HcCommand {
    HcCommand {
        program: root.join("no-hc"),
        ..HcCommand::default()
    }
}

/// Until the fake streamer's calls satisfy `done`.
async fn calls_until(backend: &FakeScreenBackend, done: impl Fn(&[ScreenCall]) -> bool) {
    tokio::time::timeout(support::WAIT, async {
        while !done(&backend.calls()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the streamer saw {:?}", backend.calls()));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn one_device_holds_the_screen_until_its_link_drops() {
    let dir = support::scratch();
    let root = dir.path();
    let backend = FakeScreenBackend::default();
    let (host, peers, _seen) = start_daemon_with(root, no_hc(root), Some(backend.clone())).await;
    peers.roster(
        [1, 2].map(Phone::known).into(),
        paths(&[1, 2], &PathKind::Direct),
    );
    // A stream left from before the daemon ends first.
    calls_until(&backend, |c| c == [ScreenCall::Stop]).await;

    let mut a = Phone::connect(1, host, &peers).await;
    let mut b = Phone::connect(2, host, &peers).await;

    // Pairing before there is a screen is refused.
    let early = a
        .ask(Request::ScreenPair {
            hold: 1,
            pin: "1234".to_owned(),
            attempt: 7,
        })
        .await;
    assert!(
        matches!(&early, Reply::Refused(r) if r.why == Refused::ScreenOff),
        "{early:?}"
    );

    // The host says its screen's size, for the phone to stream it at.
    let started = a.ask(START).await;
    let first = hold(&started);
    assert_eq!(
        started,
        Reply::Screen {
            port: FAKE_SCREEN_PORT,
            width: FAKE_SCREEN_SIZE.0,
            height: FAKE_SCREEN_SIZE.1,
            hold: first,
        }
    );
    assert!(backend.up());

    // The other phone is refused while the first holds it, and cannot
    // take it away.
    let refused = b.ask(START).await;
    assert!(
        matches!(&refused, Reply::Refused(r) if r.why == Refused::ScreenBusy),
        "{refused:?}"
    );
    assert_eq!(
        b.ask(Request::ScreenStop { hold: first }).await,
        Reply::Done
    );
    assert!(backend.up());

    // Pairing enters the PIN under the phone's name; a malformed PIN never
    // reaches the streamer.
    let bad = a
        .ask(Request::ScreenPair {
            hold: first,
            pin: "12345".to_owned(),
            attempt: 7,
        })
        .await;
    assert!(
        matches!(&bad, Reply::Refused(r) if r.why == Refused::BadPin),
        "{bad:?}"
    );
    assert_eq!(
        a.ask(Request::ScreenPair {
            hold: first,
            pin: "0042".to_owned(),
            attempt: 7,
        })
        .await,
        Reply::Done
    );

    // Asked again by its holder, it starts again, under a hold of its own:
    // the stop meant for the first start (a view closed as the next one
    // opened) leaves it be, and so does a pairing under the old hold.
    let second = hold(&a.ask(START).await);
    assert_ne!(second, first);
    assert_eq!(
        a.ask(Request::ScreenStop { hold: first }).await,
        Reply::Done
    );
    assert!(backend.up(), "a stop for an earlier start ended the stream");
    let stale = a
        .ask(Request::ScreenPair {
            hold: first,
            pin: "0042".to_owned(),
            attempt: 7,
        })
        .await;
    assert!(
        matches!(&stale, Reply::Refused(r) if r.why == Refused::ScreenOff),
        "{stale:?}"
    );

    // The holder's link drops: the stream ends, and the other phone can
    // have it.
    a.lose();
    calls_until(&backend, |c| c.last() == Some(&ScreenCall::Stop)).await;
    assert!(!backend.up());
    let held = hold(&b.ask(START).await);
    assert_eq!(b.ask(Request::ScreenStop { hold: held }).await, Reply::Done);

    assert_eq!(
        backend.calls(),
        [
            ScreenCall::Stop,
            ScreenCall::Start,
            ScreenCall::Pair(phone_1_pairing()),
            ScreenCall::Start,
            ScreenCall::Stop,
            ScreenCall::Start,
            ScreenCall::Stop,
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_host_without_a_remote_desktop_says_so() {
    let dir = support::scratch();
    let root = dir.path();
    let (host, peers, _seen) = start_daemon_with(root, no_hc(root), None).await;
    peers.roster([Phone::known(1)].into(), paths(&[1], &PathKind::Direct));
    let mut a = Phone::connect(1, host, &peers).await;
    let refused = a.ask(START).await;
    assert!(
        matches!(&refused, Reply::Refused(r) if r.why == Refused::NoScreen),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_failed_pairing_is_reported() {
    let dir = support::scratch();
    let root = dir.path();
    let backend = FakeScreenBackend::default();
    backend.refuse_pairing();
    let (host, peers, _seen) = start_daemon_with(root, no_hc(root), Some(backend.clone())).await;
    peers.roster([Phone::known(1)].into(), paths(&[1], &PathKind::Direct));
    let mut a = Phone::connect(1, host, &peers).await;
    let held = hold(&a.ask(START).await);
    let refused = a
        .ask(Request::ScreenPair {
            hold: held,
            pin: "0042".to_owned(),
            attempt: 7,
        })
        .await;
    assert!(
        matches!(&refused, Reply::Refused(r) if r.why == Refused::PairingFailed),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn the_screen_streams_over_a_direct_path_only() {
    let dir = support::scratch();
    let root = dir.path();
    let backend = FakeScreenBackend::default();
    let (host, peers, _seen) = start_daemon_with(root, no_hc(root), Some(backend.clone())).await;
    let relay = PathKind::Relay {
        region: "nue".to_owned(),
    };
    peers.roster([Phone::known(1)].into(), paths(&[1], &relay));
    calls_until(&backend, |c| c == [ScreenCall::Stop]).await;
    let mut a = Phone::connect(1, host, &peers).await;

    // Through a relay, or reached no one knows how: refused, the streamer
    // untouched.
    let refused = a.ask(START).await;
    assert!(
        matches!(&refused, Reply::Refused(r) if r.why == Refused::DirectPathOnly),
        "{refused:?}"
    );
    peers.roster([Phone::known(1)].into(), BTreeMap::new());
    let unknown = a.ask(START).await;
    assert!(
        matches!(&unknown, Reply::Refused(r) if r.why == Refused::DirectPathOnly),
        "{unknown:?}"
    );
    assert_eq!(backend.calls(), [ScreenCall::Stop]);

    // Direct, it streams; the path turning to a relay ends the stream,
    // with the phone still linked.
    peers.roster([Phone::known(1)].into(), paths(&[1], &PathKind::Direct));
    let held = hold(&a.ask(START).await);
    peers.roster([Phone::known(1)].into(), paths(&[1], &relay));
    calls_until(&backend, |c| {
        c.last() == Some(&ScreenCall::Stop) && c.len() == 3
    })
    .await;
    assert!(!backend.up());
    assert_eq!(a.ask(Request::ScreenStop { hold: held }).await, Reply::Done);
}

/// A pairing that never ends holds up nothing (a stop ends it), and a
/// stop that fails keeps the screen until it ends: asked again, or by the
/// next start.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_stalled_pairing_holds_up_nothing_and_a_failed_stop_is_kept() {
    let dir = support::scratch();
    let root = dir.path();
    let backend = FakeScreenBackend::default();
    backend.hang_pairing();
    let (host, peers, _seen) = start_daemon_with(root, no_hc(root), Some(backend.clone())).await;
    peers.roster(
        [1, 2].map(Phone::known).into(),
        paths(&[1, 2], &PathKind::Direct),
    );
    let mut a = Phone::connect(1, host, &peers).await;
    let mut b = Phone::connect(2, host, &peers).await;

    let held = hold(&a.ask(START).await);
    let pairing = a
        .send(Request::ScreenPair {
            hold: held,
            pin: "0042".to_owned(),
            attempt: 7,
        })
        .await;
    calls_until(&backend, |c| matches!(c.last(), Some(ScreenCall::Pair(_)))).await;
    // The stop is answered, and the pairing ends, in either order.
    let stop = a.send(Request::ScreenStop { hold: held }).await;
    let [stopped, ended] = tokio::time::timeout(Duration::from_secs(5), a.replies([stop, pairing]))
        .await
        .expect("the stop waited behind the pairing");
    assert_eq!(stopped, Reply::Done);
    assert!(
        matches!(&ended, Reply::Refused(r) if r.why == Refused::ScreenOff),
        "{ended:?}"
    );

    // A stop that fails is said, and the stream stays someone's to end.
    let held = hold(&a.ask(START).await);
    backend.fail_stops(2);
    let failed = a.ask(Request::ScreenStop { hold: held }).await;
    assert!(
        matches!(&failed, Reply::Refused(r) if r.why == Refused::ScreenFailed),
        "{failed:?}"
    );
    assert!(backend.up());
    let refused = b.ask(START).await;
    assert!(
        matches!(&refused, Reply::Refused(r) if r.why == Refused::ScreenFailed),
        "the next start waits for the last stream to end: {refused:?}"
    );
    // The next try ends it: the other phone may have the screen.
    let held = hold(&b.ask(START).await);
    assert_eq!(b.ask(Request::ScreenStop { hold: held }).await, Reply::Done);
    assert!(!backend.up());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn what_a_daemon_before_left_streaming_ends_before_a_start() {
    let dir = support::scratch();
    let root = dir.path();
    let backend = FakeScreenBackend::default();
    // The daemon's own clearing fails, and every try after it, until
    // stops work again.
    backend.fail_stops(u32::MAX);
    let (host, peers, _seen) = start_daemon_with(root, no_hc(root), Some(backend.clone())).await;
    peers.roster([Phone::known(1)].into(), paths(&[1], &PathKind::Direct));
    let mut a = Phone::connect(1, host, &peers).await;
    let refused = a.ask(START).await;
    assert!(
        matches!(&refused, Reply::Refused(r) if r.why == Refused::ScreenFailed),
        "a start waits for the last stream to end: {refused:?}"
    );
    backend.fail_stops(0);
    let held = hold(&a.ask(START).await);
    assert_eq!(a.ask(Request::ScreenStop { hold: held }).await, Reply::Done);
}

/// What the host hears of phone 1's pairing, by PIN 0042 and attempt 7.
fn phone_1_pairing() -> ScreenPairing {
    ScreenPairing {
        pin: "0042".to_owned(),
        attempt: 7,
        device: DeviceId::new("phone1").unwrap(),
        label: "phone 1".to_owned(),
        addrs: vec!["100.64.0.1".to_owned()],
    }
}
