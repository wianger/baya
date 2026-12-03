//! Pushes end to end (design §6): an agent asks for approval, cockpitd
//! seals a push for the phone and hands it to a real push-relay, which
//! passes it to FCM (a stand-in); the phone opens it. When FCM forgets the
//! phone's token, the host drops the registration. A CRL the host learns
//! reaches the relay.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod ring;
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
use core_schema::control::{
    Control, Notice, PushMessage, PushRegistration, Reply, Request, Signature,
};
use core_schema::event::Decision;
use core_schema::frozen::cert::DeviceRole;
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::Chain;
use core_schema::hex::hex;
use core_schema::ids::DeviceId;
use ed25519_dalek::{Signer as _, SigningKey};
use net_iroh::{IrohStream, IrohTransport, Node, PeerAddr, PeerRole, revoke_device};
use ring::{NOW, Ring, public};
use serde_json::Value;
use support::{
    Client, Daemon, LOOPBACK, Logs, Process, WAIT, bin, fake, log_file, session, start_worker,
};
use testkit::FakeFcm;

/// An RSA key made for the push relay's tests and nothing else.
const KEY: &str = include_str!("../../push-relay/tests/fixtures/test-service-account-key.pem");
const PHONE: [u8; 32] = [31; 32];
const PUSH_SECRET: [u8; 32] = [32; 32];
const KID: [u8; 8] = [33; 8];

/// push-relay in `dir`, for the ring under `root_key`, sending to `fcm`:
/// the process and the relay's address.
fn start_relay(dir: &Path, root_key: [u8; 32], fcm: &FakeFcm) -> (Process, String) {
    std::fs::write(dir.join("fcm.json"), fcm.account(KEY)).unwrap();
    std::fs::write(
        dir.join("push-relay.toml"),
        format!(
            "root_key = \"{}\"\nservice_account = '{}'\nfcm_url = \"{}\"\n{LOOPBACK}",
            hex(&root_key),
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
    let next = || lines.recv_timeout(WAIT).expect("push-relay went quiet");
    let id = next().strip_prefix("relay ").unwrap().to_owned();
    let online = next();
    let direct: Vec<String> = online
        .strip_prefix("online ")
        .unwrap()
        .split(' ')
        .map(|a| format!("{:?}", a.parse::<SocketAddr>().unwrap().to_string()))
        .collect();
    let push = format!(
        "[push]\nrelay = \"{id}\"\ndirect = [{}]\n",
        direct.join(", ")
    );
    (Process(child), push)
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
async fn reply(ch0: &mut IrohStream, id: u32) -> Reply {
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

/// The phone connects and registers for pushes: its node, connection
/// and Ch0.
async fn phone(ring: &Ring, addr: &PeerAddr) -> (Node, IrohTransport, IrohStream) {
    let cert = ring
        .device(DeviceRole::Client, public(PHONE), "phone")
        .await;
    let node = ring
        .node(PHONE, Chain::Device(ring.admin.clone(), cert))
        .await;
    let transport = node.connect(addr, &[PeerRole::Host]).await.unwrap();
    let mut ch0 = transport.open(Channel::Control).await.unwrap();
    let device = DeviceId(public(PHONE));
    let push_key = push_seal::public_key(&PUSH_SECRET);
    let signed = PushRegistration::signed_bytes(&device, "phone-token", &push_key, &KID);
    let register = Control::Request {
        id: 1,
        body: Request::RegisterPush(PushRegistration {
            token: "phone-token".to_owned(),
            push_key,
            kid: KID,
            binding: Signature::from_bytes(SigningKey::from_bytes(&PHONE).sign(&signed).to_bytes()),
        }),
    };
    ch0.send(codec::encode(&register)).await.unwrap();
    assert_eq!(reply(&mut ch0, 1).await, Reply::Registered);
    (node, transport, ch0)
}

/// Waits until the host has no push registration left.
fn registrations_gone(root: &Path) {
    let deadline = Instant::now() + WAIT;
    loop {
        let trust =
            store_sqlite::HostTrust::open(&store_sqlite::StoreRoot::new(root), || unreachable!())
                .unwrap();
        if trust.registrations().unwrap().is_empty() {
            return;
        }
        assert!(Instant::now() < deadline, "the registration stayed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A CRL the host learns is passed on to the relay, which keeps it.
async fn crl_reaches_the_relay(ring: &Ring, admin: &Node, addr: &PeerAddr, relay_dir: &Path) {
    let other = ring
        .device(DeviceRole::Client, public([34; 32]), "lost")
        .await;
    let mut crl = Crl::default();
    crl.insert(
        revoke_device(&ring.signer, &ring.admin, other.cert_id, NOW)
            .await
            .unwrap(),
    )
    .unwrap();
    let to_host = admin.connect(addr, &[PeerRole::Host]).await.unwrap();
    let mut ch0 = to_host.open(Channel::Control).await.unwrap();
    let notice = Control::Notice(Notice::Crl {
        crl: crl.encode(),
        issuers: vec![ring.admin.encode()],
    });
    ch0.send(codec::encode(&notice)).await.unwrap();
    let kept = relay_dir.join("crl.bin");
    let deadline = Instant::now() + WAIT;
    while !kept.exists() {
        assert!(Instant::now() < deadline, "the relay never kept the CRL");
        tokio::time::sleep(Duration::from_millis(20)).await;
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
    let ring = Ring::new();
    let fcm = FakeFcm::start("cockpit-test", |_, _| {}).await;
    let (_relay, push) = start_relay(&relay_dir, ring.root.public(), &fcm);
    std::fs::write(root.join("cockpit.toml"), format!("{LOOPBACK}{push}")).unwrap();
    let daemon = Daemon::start(&root);
    let (host, admin, addr) = ring.enroll(&daemon).await;
    let (_phone, _to_host, mut ch0) = phone(&ring, &addr).await;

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

    crl_reaches_the_relay(&ring, &admin, &addr, &relay_dir).await;
}
