//! The remote desktop's virtual screen over Ch0 (design §8, P8
//! acceptance): one device holds it, pairing goes through the host, and
//! the screen goes when its holder's link drops. cockpitd in this process,
//! a fake streamer, phones on in-memory links.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::time::Duration;

use std::collections::BTreeMap;

use core_ports::ScreenRequest;
use core_schema::control::{PathKind, Reply, Request};
use core_schema::ids::DeviceId;
use support::phone::{Phone, start_daemon_with};
use term_herdr::HcCommand;
use testkit::{FAKE_SCREEN_PORT, FakeScreenBackend, ScreenCall};

const START: Request = Request::ScreenStart {
    width: 2424,
    height: 1080,
    fps: 60,
};

fn wanted() -> ScreenRequest {
    ScreenRequest {
        width: 2424,
        height: 1080,
        fps: 60,
    }
}

/// Phones `ns`, each reached as `path`.
fn paths(ns: &[u8], path: &PathKind) -> BTreeMap<DeviceId, PathKind> {
    ns.iter()
        .map(|&n| (Phone::known(n).id, path.clone()))
        .collect()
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
    // A screen left from before the daemon goes first.
    calls_until(&backend, |c| c == [ScreenCall::Stop]).await;

    let mut a = Phone::connect(1, host, &peers).await;
    let mut b = Phone::connect(2, host, &peers).await;

    // Pairing before there is a screen is refused.
    let early = a
        .ask(Request::ScreenPair {
            pin: "1234".to_owned(),
        })
        .await;
    assert!(matches!(early, Reply::Refused(_)), "{early:?}");

    assert_eq!(
        a.ask(START).await,
        Reply::Screen {
            port: FAKE_SCREEN_PORT
        }
    );
    assert_eq!(backend.up(), Some(wanted()));

    // The other phone is refused while the first holds it, and cannot
    // take it away.
    let refused = b.ask(START).await;
    assert!(matches!(refused, Reply::Refused(_)), "{refused:?}");
    assert_eq!(b.ask(Request::ScreenStop).await, Reply::Done);
    assert_eq!(backend.up(), Some(wanted()));

    // Pairing enters the PIN under the phone's name; a malformed PIN never
    // reaches the streamer.
    let bad = a
        .ask(Request::ScreenPair {
            pin: "12345".to_owned(),
        })
        .await;
    assert!(matches!(bad, Reply::Refused(_)), "{bad:?}");
    assert_eq!(
        a.ask(Request::ScreenPair {
            pin: "0042".to_owned(),
        })
        .await,
        Reply::Done
    );

    // Asked again at another size, the screen is made anew.
    let rotated = Request::ScreenStart {
        width: 1080,
        height: 2424,
        fps: 60,
    };
    assert!(matches!(a.ask(rotated).await, Reply::Screen { .. }));

    // The holder's link drops: the screen goes, and the other phone can
    // have it.
    a.lose();
    calls_until(&backend, |c| c.last() == Some(&ScreenCall::Stop)).await;
    assert_eq!(backend.up(), None);
    assert!(matches!(b.ask(START).await, Reply::Screen { .. }));
    assert_eq!(b.ask(Request::ScreenStop).await, Reply::Done);

    assert_eq!(
        backend.calls(),
        [
            ScreenCall::Stop,
            ScreenCall::Start(wanted()),
            ScreenCall::Pair {
                pin: "0042".to_owned(),
                name: "phone 1".to_owned(),
                addrs: vec!["100.64.0.1".to_owned()],
            },
            ScreenCall::Start(ScreenRequest {
                width: 1080,
                height: 2424,
                fps: 60,
            }),
            ScreenCall::Stop,
            ScreenCall::Start(wanted()),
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
    assert!(matches!(refused, Reply::Refused(_)), "{refused:?}");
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
    assert!(matches!(a.ask(START).await, Reply::Screen { .. }));
    let refused = a
        .ask(Request::ScreenPair {
            pin: "0042".to_owned(),
        })
        .await;
    assert!(matches!(refused, Reply::Refused(_)), "{refused:?}");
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
    assert!(matches!(refused, Reply::Refused(_)), "{refused:?}");
    peers.roster([Phone::known(1)].into(), BTreeMap::new());
    let unknown = a.ask(START).await;
    assert!(matches!(unknown, Reply::Refused(_)), "{unknown:?}");
    assert_eq!(backend.calls(), [ScreenCall::Stop]);

    // Direct, it streams; the path turning to a relay takes the screen
    // away, with the phone still linked.
    peers.roster([Phone::known(1)].into(), paths(&[1], &PathKind::Direct));
    assert!(matches!(a.ask(START).await, Reply::Screen { .. }));
    peers.roster([Phone::known(1)].into(), paths(&[1], &relay));
    calls_until(&backend, |c| {
        c.last() == Some(&ScreenCall::Stop) && c.len() == 3
    })
    .await;
    assert_eq!(backend.up(), None);
    assert_eq!(a.ask(Request::ScreenStop).await, Reply::Done);
}
