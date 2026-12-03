//! The host ↔ push relay link (ALPN `cockpit-push`): hosts of the ring are
//! served, nothing else is, and a CRL cuts a host off at once.

mod common;

use common::{NOW, QUICK, Ring, iroh_addr, node, public, raw_endpoint, secret, version};
use core_ports::CloseReason;
use core_schema::frozen::cert::DeviceRole;
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{Chain, Hello, REJECT_MAGIC};
use core_schema::ids::DeviceId;
use core_schema::push::{PUSH_ALPN, PushOutcome, PushPriority, PushReply, PushRequest, SealedPush};
use net_iroh::{
    Ended, HandshakeError, Network, PeerRole, PushIncoming, PushListener, TrustError, revoke_device,
};

const ADMIN: u8 = 1;
const HOST: u8 = 2;
const PHONE: u8 = 3;
const RELAY: u8 = 9;

async fn relay(ring: &Ring) -> PushListener {
    PushListener::bind(secret(RELAY), Network::loopback(), ring.trust(), version())
        .await
        .unwrap()
}

async fn incoming(relay: &PushListener) -> PushIncoming {
    tokio::time::timeout(QUICK, relay.accept())
        .await
        .expect("an incoming attempt")
        .expect("the relay accepts")
}

fn push() -> SealedPush {
    SealedPush {
        token: "fcm-token".to_owned(),
        priority: PushPriority::High,
        ttl_secs: 600,
        kid: [7; 8],
        ct: vec![1, 2, 3],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_is_served_and_cut_off_when_revoked() {
    let ring = Ring::new(3);
    let admin = ring.admin(secret(ADMIN), "admin");
    let host_cert = ring
        .device(&admin, DeviceRole::Host, secret(HOST), "workstation")
        .await;
    let host = node(
        secret(HOST),
        Chain::Device(admin.cert.clone(), host_cert.clone()),
        &[],
        ring.trust(),
    )
    .await;
    let relay = relay(&ring).await;
    let addr = relay.addr();

    let (link, at_relay) = tokio::join!(host.connect_push(&addr), incoming(&relay));
    let link = link.unwrap();
    let PushIncoming::Connected(caller) = at_relay else {
        panic!("refused: {at_relay:?}");
    };
    assert_eq!(caller.peer().role, PeerRole::Host);
    assert_eq!(caller.peer().device, DeviceId(public(secret(HOST))));

    // Requests come one by one, each answered.
    let serve = async {
        for reply in [
            PushReply::Sent(PushOutcome::TokenInvalidated),
            PushReply::Merged,
        ] {
            let (request, responder) = caller.next().await.unwrap().unwrap();
            assert!(matches!(
                (&request, &reply),
                (PushRequest::Send(_), PushReply::Sent(_))
                    | (PushRequest::Crl { .. }, PushReply::Merged)
            ));
            responder.reply(&reply).await.unwrap();
        }
    };
    let crl = PushRequest::Crl {
        crl: Crl::default().encode(),
        issuers: Vec::new(),
    };
    let calls = async {
        (
            link.call(&PushRequest::Send(push())).await.unwrap(),
            link.call(&crl).await.unwrap(),
        )
    };
    let ((), replies) = tokio::join!(serve, calls);
    assert_eq!(
        replies,
        (
            PushReply::Sent(PushOutcome::TokenInvalidated),
            PushReply::Merged
        )
    );

    // The Admin revokes the host: its link closes at once.
    let mut revocations = Crl::default();
    revocations
        .insert(
            revoke_device(&admin.signer, &admin.cert, host_cert.cert_id, NOW)
                .await
                .unwrap(),
        )
        .unwrap();
    let merged = relay
        .merge_crl(&revocations, std::slice::from_ref(&admin.cert))
        .unwrap();
    assert_eq!(merged.new, 1);
    assert_eq!(merged.revoked.len(), 1);
    assert!(!relay.still_trusted(caller.peer()));
    let ended = tokio::time::timeout(QUICK, link.closed()).await.unwrap();
    assert_eq!(ended, Ended::ByPeer(CloseReason::Revoked));
    assert!(link.is_closed());

    let (again, at_relay) = tokio::join!(host.connect_push(&addr), incoming(&relay));
    assert!(
        matches!(again, Err(HandshakeError::Refused(CloseReason::Untrusted))),
        "{again:?}"
    );
    assert!(matches!(
        at_relay,
        PushIncoming::Rejected {
            error: HandshakeError::Untrusted(TrustError::DeviceRevoked),
            ..
        }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_hosts_of_the_ring_on_the_same_protocol_get_in() {
    let ring = Ring::new(4);
    let admin = ring.admin(secret(ADMIN), "admin");
    let phone_cert = ring
        .device(&admin, DeviceRole::Client, secret(PHONE), "phone")
        .await;
    let phone = node(
        secret(PHONE),
        Chain::Device(admin.cert.clone(), phone_cert),
        &[],
        ring.trust(),
    )
    .await;
    let relay = relay(&ring).await;
    let addr = relay.addr();

    // A client is not a host.
    let (dial, at_relay) = tokio::join!(phone.connect_push(&addr), incoming(&relay));
    assert!(
        matches!(dial, Err(HandshakeError::Refused(CloseReason::Untrusted))),
        "{dial:?}"
    );
    assert!(matches!(
        at_relay,
        PushIncoming::Rejected {
            error: HandshakeError::Untrusted(TrustError::RoleNotAllowed(PeerRole::Client)),
            ..
        }
    ));

    // A host of another ring is not trusted.
    let other = Ring::new(5);
    let other_admin = other.admin(secret(ADMIN), "admin");
    let stranger_cert = other
        .device(&other_admin, DeviceRole::Host, secret(HOST), "stranger")
        .await;
    let stranger = node(
        secret(HOST),
        Chain::Device(other_admin.cert.clone(), stranger_cert),
        &[],
        other.trust(),
    )
    .await;
    let (dial, _) = tokio::join!(stranger.connect_push(&addr), incoming(&relay));
    assert!(
        matches!(dial, Err(HandshakeError::Refused(CloseReason::Untrusted))),
        "{dial:?}"
    );

    // Another push protocol is told so, with the relay's version.
    let raw = raw_endpoint(secret(30), Vec::new()).await;
    let conn = raw.connect(iroh_addr(&addr), PUSH_ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let hello = Hello {
        schema_hash: [0; 32],
        build_version: version(),
        certs: Chain::Admin(admin.cert.clone()).to_slots(),
    };
    send.write_all(&hello.encode()).await.unwrap();
    send.finish().unwrap();
    let (answer, at_relay) = tokio::join!(recv.read_to_end(1024), incoming(&relay));
    assert!(answer.unwrap().starts_with(&REJECT_MAGIC));
    assert!(matches!(
        at_relay,
        PushIncoming::Rejected {
            error: HandshakeError::VersionMismatch { .. },
            ..
        }
    ));
}
