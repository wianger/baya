//! Pushes end to end (design §6): an agent asks for approval, cockpitd
//! seals a push for the phone and hands it to a real push-relay, found in
//! the Tailnet by its tag, which passes it to FCM (a stand-in); the phone
//! opens it. When FCM forgets the phone's token, the host drops the
//! registration.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::io::{BufRead as _, BufReader};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use core_ports::{Channel, Duplex as _, Transport as _};
use core_schema::codec;
use core_schema::control::{Control, PushMessage, PushRegistration, Reply, Request};
use core_schema::event::Decision;
use core_schema::hex::hex;
use core_schema::ids::DeviceId;
use net_tailscale::{COCKPIT_PORT, DialOptions, LinkConfig, LinkStream, PUSH_PORT, TcpLink};
use serde_json::Value;
use support::{
    Client, Daemon, FakeNet, Logs, Process, WAIT, bin, configure, fake, log_file, session,
    start_worker,
};
use testkit::FakeFcm;

/// An RSA key made for the push relay's tests and nothing else.
const KEY: &str = include_str!("../../push-relay/tests/fixtures/test-service-account-key.pem");
const PUSH_SECRET: [u8; 32] = [32; 32];
const KID: [u8; 8] = [33; 8];

/// push-relay in `dir`, on the Tailnet as `tailnet` says, sending to
/// `fcm`: the process, once it is online at `expected`.
fn start_relay(dir: &Path, tailnet: &str, fcm: &FakeFcm, expected: SocketAddr) -> Process {
    std::fs::write(dir.join("fcm.json"), fcm.account(KEY)).unwrap();
    std::fs::write(
        dir.join("push-relay.toml"),
        format!(
            "service_account = '{}'\nfcm_url = \"{}\"\n{tailnet}",
            dir.join("fcm.json").display(),
            fcm.base
        ),
    )
    .unwrap();
    let mut child = Command::new(bin("push-relay"))
        .arg("--root")
        .arg(dir)
        .stdout(Stdio::piped())
        .stderr(log_file(dir, "push-relay"))
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (tx, lines) = std_mpsc::channel();
    std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let online = lines.recv_timeout(WAIT).expect("push-relay went quiet");
    assert_eq!(online, format!("online Rpush {expected}"));
    Process(child)
}

/// Waits until `pick` finds something in what FCM received.
fn fcm_saw<T>(fcm: &FakeFcm, mut pick: impl FnMut(&[Value]) -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = pick(&fcm.state().messages) {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "FCM saw {:?}",
            fcm.state().messages
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The push FCM received, as the phone opens it.
fn opened(message: &Value) -> PushMessage {
    let data = &message["message"]["data"];
    let decode = |field: &str| {
        URL_SAFE_NO_PAD
            .decode(data[field].as_str().unwrap())
            .unwrap()
    };
    assert_eq!(decode("kid"), KID);
    push_seal::open(&PUSH_SECRET, &KID, &decode("ct")).unwrap()
}

/// The host's reply to request `id` on Ch0, past any notices.
async fn reply(ch0: &mut LinkStream, id: u32) -> Reply {
    loop {
        let frame = tokio::time::timeout(WAIT, ch0.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match codec::decode::<Control>(&frame).unwrap() {
            Control::Reply { id: got, body } if got == id => return body,
            Control::Notice(_) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}

/// The phone at `from` links to the host at `host` and registers for
/// pushes: its link and Ch0.
async fn phone(from: SocketAddr, host: SocketAddr) -> (TcpLink, LinkStream) {
    let link = net_tailscale::dial(
        host,
        &DialOptions {
            bind: Some(from.ip()),
            link: LinkConfig::default(),
        },
    )
    .await
    .unwrap();
    let mut ch0 = link.take(Channel::Control).unwrap();
    let register = Control::Request {
        id: 1,
        body: Request::RegisterPush(PushRegistration {
            token: "phone-token".to_owned(),
            push_key: push_seal::public_key(&PUSH_SECRET),
            kid: KID,
        }),
    };
    ch0.send(codec::encode(&register)).await.unwrap();
    assert_eq!(reply(&mut ch0, 1).await, Reply::Registered);
    (link, ch0)
}

/// Waits until the host has no push registration left.
fn registrations_gone(root: &Path) {
    let deadline = Instant::now() + WAIT;
    loop {
        let push = store_sqlite::HostPush::open(&store_sqlite::StoreRoot::new(root)).unwrap();
        if push.registrations().unwrap().is_empty() {
            return;
        }
        assert!(Instant::now() < deadline, "the registration stayed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn an_approval_is_pushed_through_the_relay_to_the_phone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("host");
    let relay_dir = dir.path().join("relay");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&relay_dir).unwrap();
    let _logs = Logs(root.clone());
    let _relay_logs = Logs(relay_dir.clone());
    let mut net = FakeNet::new(212, dir.path());
    let host_node = net.host("Hpush", 1);
    let relay_node = net.relay("Rpush", 3);
    let phone_node = net.phone("Ppush", 4);
    let fcm = FakeFcm::start("cockpit-test", |_, _| {}).await;
    let relay_tailnet = net.serve("Rpush");
    let _relay = start_relay(
        &relay_dir,
        &relay_tailnet,
        &fcm,
        SocketAddr::new(relay_node.ips[0], PUSH_PORT),
    );
    configure(&root, &net.serve("Hpush"));
    let daemon = Daemon::start(&root);
    let host = DeviceId::new(&daemon.line("host ")).unwrap();
    daemon.line("online ");
    let (_link, mut ch0) = phone(
        SocketAddr::new(phone_node.ips[0], 0),
        SocketAddr::new(host_node.ips[0], COCKPIT_PORT),
    )
    .await;

    // An agent asks: the phone's push reaches FCM, sealed, HIGH.
    let cwd = tempfile::tempdir().unwrap();
    let s = session(41);
    let _worker = start_worker(&root, cwd.path(), s, &fake("v2", "ask"));
    let mut client = Client::connect(&root, s).await;
    daemon.expect(&format!("live {}", hex(&s.0)));
    client.prompt(1).await;
    let (request_id, fence_epoch) = client.asked().await;
    let message = fcm_saw(&fcm, |m| m.first().cloned());
    assert_eq!(message["message"]["token"], "phone-token");
    assert_eq!(message["message"]["android"]["priority"], "HIGH");
    let PushMessage::Approval { approval, ttl_secs } = opened(&message) else {
        panic!("not an approval");
    };
    assert_eq!(
        (approval.host, approval.session, approval.request_id),
        (host, s, request_id)
    );
    assert!((540..=600).contains(&ttl_secs), "{ttl_secs}");

    // The phone decides.
    let resolve = Control::Request {
        id: 2,
        body: Request::Resolve {
            session: s,
            request_id,
            fence_epoch,
            decision: Decision::Selected("allow".to_owned()),
        },
    };
    ch0.send(codec::encode(&resolve)).await.unwrap();
    assert_eq!(reply(&mut ch0, 2).await, Reply::Resolved);

    // FCM forgets the token: the next push finds out, and the host drops
    // the registration.
    fcm.state().dead_tokens.push("phone-token".to_owned());
    client.prompt(2).await;
    let (second, _) = client.asked().await;
    assert_ne!(second, request_id);
    fcm_saw(&fcm, |m| (m.len() >= 2).then_some(()));
    registrations_gone(&root);
}
