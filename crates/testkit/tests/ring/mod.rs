//! The Trust Ring of the network tests: a Root, one Admin, and the
//! enrollment of a cockpitd from the ticket it prints.

#![allow(dead_code, reason = "each test binary uses part of this module")]

use std::net::SocketAddr;

use core_ports::Rng as _;
use core_schema::frozen::cert::{AdminCert, DeviceCert, DeviceRole, Label};
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{BuildVersion, Chain};
use core_schema::hex::unhex;
use core_schema::ids::{DeviceId, UnixMillis};
use core_schema::net::EnrollOffer;
use ed25519_dalek::SigningKey;
use net_iroh::{
    Network, Node, NodeConfig, PeerAddr, RootKey, TrustRing, issue_device, new_cert_id,
    ticket_from_text,
};
use testkit::{SeqRng, SoftSigner};

use crate::support::Daemon;

pub(crate) const NOW: UnixMillis = UnixMillis(1_764_720_000_000);

pub(crate) fn public(secret: [u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(&secret).verifying_key().to_bytes()
}

/// The Trust Ring of the test: a Root and one Admin.
pub(crate) struct Ring {
    pub(crate) rng: SeqRng,
    pub(crate) root: RootKey,
    pub(crate) admin: AdminCert,
    pub(crate) signer: SoftSigner,
}

pub(crate) const ADMIN: [u8; 32] = [11; 32];

impl Ring {
    pub(crate) fn new() -> Self {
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

    pub(crate) async fn device(&self, role: DeviceRole, key: [u8; 32], label: &str) -> DeviceCert {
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

    pub(crate) async fn node(&self, secret: [u8; 32], chain: Chain) -> Node {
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

    /// Enrolls the host `daemon` runs from the ticket it shows: its ID,
    /// the Admin's node, and where the host is.
    pub(crate) async fn enroll(&self, daemon: &Daemon) -> (DeviceId, Node, PeerAddr) {
        let host = DeviceId(unhex(&daemon.line("host ")).unwrap());
        let ticket = ticket_from_text(&daemon.line("enroll ")).unwrap();
        assert_eq!(ticket.host, host.0);
        let host_cert = self
            .device(DeviceRole::Host, ticket.host, &ticket.label)
            .await;
        let admin = self.node(ADMIN, Chain::Admin(self.admin.clone())).await;
        let offer = EnrollOffer {
            token: ticket.token,
            root_key: self.root.public(),
            host_cert: host_cert.encode(),
            crl: Crl::default().encode(),
            issuers: Vec::new(),
        };
        admin.enroll(&ticket, &offer).await.unwrap();
        let addr = online(daemon, host);
        (host, admin, addr)
    }
}

/// Where cockpitd says it is.
pub(crate) fn online(daemon: &Daemon, host: DeviceId) -> PeerAddr {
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
