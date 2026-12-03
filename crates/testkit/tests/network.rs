//! A host on the network (design §4, §7): cockpitd shows a ticket, an
//! Admin enrolls it, clients connect. A CRL from the Admin cuts the
//! revoked client off at once, reaches the other client, and stays in
//! force after the host restarts.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use core_ports::{Channel, CloseReason, Duplex as _, Rng as _, Transport as _};
use core_schema::codec;
use core_schema::control::{Control, Notice, PushRegistration, Reply, Request, Signature};
use core_schema::frozen::cert::{AdminCert, DeviceCert, DeviceRole, Label};
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{BuildVersion, Chain};
use core_schema::hex::unhex;
use core_schema::ids::{DeviceId, UnixMillis};
use core_schema::net::EnrollOffer;
use ed25519_dalek::{Signer as _, SigningKey};
use net_iroh::{
    HandshakeError, Network, Node, NodeConfig, PeerAddr, PeerRole, RootKey, TrustRing,
    issue_device, new_cert_id, revoke_device, ticket_from_text,
};
use support::{Daemon, Logs};
use testkit::{SeqRng, SoftSigner};

const NOW: UnixMillis = UnixMillis(1_764_720_000_000);
const QUICK: Duration = Duration::from_secs(5);

fn public(secret: [u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(&secret).verifying_key().to_bytes()
}

/// The Trust Ring of the test: a Root and one Admin.
struct Ring {
    rng: SeqRng,
    root: RootKey,
    admin: AdminCert,
    signer: SoftSigner,
}

const ADMIN: [u8; 32] = [11; 32];

impl Ring {
    fn new() -> Self {
        let rng = SeqRng::new(7);
        let root = RootKey::generate(&rng);
        let mut seed = [0; 32];
        rng.fill(&mut seed);
        let signer = SoftSigner::from_seed(seed);
        let admin = root.issue_admin(
            new_cert_id(&rng),
            NOW,
            public(ADMIN),
            core_ports::HardwareSigner::public_key(&signer),
            Label::new("admin").unwrap(),
        );
        Self {
            rng,
            root,
            admin,
            signer,
        }
    }

    async fn device(&self, role: DeviceRole, key: [u8; 32], label: &str) -> DeviceCert {
        issue_device(
            &self.signer,
            &self.admin,
            new_cert_id(&self.rng),
            role,
            NOW,
            key,
            Label::new(label).unwrap(),
        )
        .await
        .unwrap()
    }

    async fn node(&self, secret: [u8; 32], chain: Chain) -> Node {
        Node::bind(
            NodeConfig {
                secret_key: secret,
                chain,
                build_version: BuildVersion::new("0.1.0+test").unwrap(),
                accept: Vec::new(),
                network: Network::loopback(),
            },
            TrustRing::new(self.root.public()).unwrap(),
        )
        .await
        .unwrap()
    }
}

/// Where cockpitd says it is.
fn online(daemon: &Daemon, host: DeviceId) -> PeerAddr {
    let direct = daemon
        .line("online ")
        .split(' ')
        .map(|addr| addr.parse::<SocketAddr>().unwrap())
        .collect();
    PeerAddr {
        id: host,
        relays: Vec::new(),
        direct,
    }
}

/// A client on the host: its node, its connection's Ch0.
struct Phone {
    secret: [u8; 32],
    cert: DeviceCert,
    node: Node,
    transport: net_iroh::IrohTransport,
    ch0: net_iroh::IrohStream,
}

impl Phone {
    async fn connect(ring: &Ring, secret: [u8; 32], addr: &PeerAddr) -> Self {
        let cert = ring
            .device(DeviceRole::Client, public(secret), "phone")
            .await;
        let node = ring
            .node(secret, Chain::Device(ring.admin.clone(), cert.clone()))
            .await;
        let transport = node.connect(addr, &[PeerRole::Host]).await.unwrap();
        let ch0 = transport.open(Channel::Control).await.unwrap();
        Self {
            secret,
            cert,
            node,
            transport,
            ch0,
        }
    }

    async fn frame(&mut self) -> Control {
        let frame = tokio::time::timeout(QUICK, self.ch0.recv())
            .await
            .expect("the host went quiet")
            .unwrap()
            .expect("the host closed Ch0");
        codec::decode(&frame).unwrap()
    }

    /// A request the host serves only to a verified client.
    async fn register(&mut self) {
        let device = DeviceId(public(self.secret));
        let push_key = push_seal::public_key(&[5; 32]);
        let kid = [1; 8];
        let signed = PushRegistration::signed_bytes(&device, "token", &push_key, &kid);
        let binding = SigningKey::from_bytes(&self.secret)
            .sign(&signed)
            .to_bytes();
        let request = Control::Request {
            id: 1,
            body: Request::RegisterPush(PushRegistration {
                token: "token".to_owned(),
                push_key,
                kid,
                binding: Signature::from_bytes(binding),
            }),
        };
        self.ch0.send(codec::encode(&request)).await.unwrap();
        assert_eq!(
            self.frame().await,
            Control::Reply {
                id: 1,
                body: Reply::Registered
            }
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn an_enrolled_host_serves_clients_until_they_are_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let ring = Ring::new();

    // Not enrolled: cockpitd shows a ticket, and the Admin uses it.
    let mut daemon = Daemon::start(root);
    let host = DeviceId(unhex(&daemon.line("host ")).unwrap());
    let ticket = ticket_from_text(&daemon.line("enroll ")).unwrap();
    assert_eq!(ticket.host, host.0);
    let host_cert = ring
        .device(DeviceRole::Host, ticket.host, &ticket.label)
        .await;
    let admin = ring.node(ADMIN, Chain::Admin(ring.admin.clone())).await;
    let offer = EnrollOffer {
        token: ticket.token,
        root_key: ring.root.public(),
        host_cert: host_cert.encode(),
        crl: Crl::default().encode(),
        issuers: Vec::new(),
    };
    admin.enroll(&ticket, &offer).await.unwrap();
    let addr = online(&daemon, host);

    // Two clients connect and are served.
    let mut revoked = Phone::connect(&ring, [21; 32], &addr).await;
    let mut kept = Phone::connect(&ring, [22; 32], &addr).await;
    revoked.register().await;
    kept.register().await;

    // The Admin revokes one of them.
    let entry = revoke_device(&ring.signer, &ring.admin, revoked.cert.cert_id, NOW)
        .await
        .unwrap();
    let mut crl = Crl::default();
    crl.insert(entry).unwrap();
    let to_host = admin.connect(&addr, &[PeerRole::Host]).await.unwrap();
    let mut ch0 = to_host.open(Channel::Control).await.unwrap();
    let notice = Control::Notice(Notice::Crl {
        crl: crl.encode(),
        issuers: vec![ring.admin.encode()],
    });
    ch0.send(codec::encode(&notice)).await.unwrap();

    // Cut off at once; the other client hears of it.
    let ended = tokio::time::timeout(QUICK, revoked.transport.closed())
        .await
        .unwrap();
    assert_eq!(ended, net_iroh::Ended::ByPeer(CloseReason::Revoked));
    assert_eq!(kept.frame().await, notice);

    // The host comes back enrolled, and the revocation holds.
    daemon.process.kill();
    drop(daemon);
    daemon = Daemon::start(root);
    assert_eq!(DeviceId(unhex(&daemon.line("host ")).unwrap()), host);
    let addr = online(&daemon, host);
    let refused = revoked.node.connect(&addr, &[PeerRole::Host]).await;
    assert!(
        matches!(
            refused,
            Err(HandshakeError::Refused(CloseReason::Untrusted))
        ),
        "{refused:?}"
    );
    kept.transport.close(CloseReason::Normal);
    kept.transport = kept.node.connect(&addr, &[PeerRole::Host]).await.unwrap();
    kept.ch0 = kept.transport.open(Channel::Control).await.unwrap();
    // A host with a CRL passes it to whoever connects.
    assert_eq!(kept.frame().await, notice);
    kept.register().await;
}
