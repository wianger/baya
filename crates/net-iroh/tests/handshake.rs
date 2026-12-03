//! Acceptance (design P3): the handshake admits exactly the devices the
//! Trust Ring vouches for, over a real iroh connection on loopback.

mod common;

use std::time::Instant;

use common::*;
use core_ports::{Channel, CloseReason, Duplex as _, PathKind, Transport as _};
use core_schema::frozen::cert::DeviceRole;
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::{
    CertSlots, Chain, Hello, MAX_HELLO_LEN, Partial, REJECT_MAGIC, Reject,
};
use core_schema::ids::DeviceId;
use net_iroh::{Ended, HandshakeError, Incoming, PeerRole, TrustError, revoke_device};

const HOST: u8 = 10;
const PHONE: u8 = 20;
const ADMIN: u8 = 30;

const HOST_ACCEPTS: &[PeerRole] = &[PeerRole::Admin, PeerRole::Client];
const DIALS_HOST: &[PeerRole] = &[PeerRole::Host];

struct World {
    ring: Ring,
    admin: Admin,
    host: Chain,
    phone: Chain,
}

async fn world() -> World {
    let ring = Ring::new(1);
    let admin = ring.admin(secret(ADMIN), "Pixel 10a");
    let host = ring
        .device(&admin, DeviceRole::Host, secret(HOST), "workstation")
        .await;
    let phone = ring
        .device(&admin, DeviceRole::Client, secret(PHONE), "tablet")
        .await;
    World {
        host: Chain::Device(admin.cert.clone(), host),
        phone: Chain::Device(admin.cert.clone(), phone),
        ring,
        admin,
    }
}

async fn host(w: &World) -> net_iroh::Node {
    node(secret(HOST), w.host.clone(), HOST_ACCEPTS, w.ring.trust()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_verified_connection_meets_the_transport_contract() {
    let w = world().await;
    let host = host(&w).await;
    let phone = node(secret(PHONE), w.phone.clone(), &[], w.ring.trust()).await;

    let (to_host, at_host) = link_ok(&phone, &host).await;
    let to_host = to_host.unwrap();
    assert_eq!(to_host.peer().role, PeerRole::Host);
    assert_eq!(to_host.peer().label, "workstation");
    assert_eq!(at_host.peer().role, PeerRole::Client);
    assert_eq!(at_host.peer().device, DeviceId(public(secret(PHONE))));

    testkit::contract::transport(
        &to_host,
        &at_host,
        DeviceId(public(secret(PHONE))),
        DeviceId(public(secret(HOST))),
    )
    .await;
    let path = to_host.path();
    assert_eq!(path.kind, PathKind::Direct);
    assert!(!path.local_scope, "loopback is not a LAN path");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_connects_with_its_single_certificate() {
    let w = world().await;
    let host = host(&w).await;
    let admin = node(
        w.admin.secret,
        Chain::Admin(w.admin.cert.clone()),
        &[],
        w.ring.trust(),
    )
    .await;
    let (to_host, at_host) = link_ok(&admin, &host).await;
    assert_eq!(to_host.unwrap().peer().role, PeerRole::Host);
    assert_eq!(at_host.peer().role, PeerRole::Admin);
    assert_eq!(at_host.peer().label, "Pixel 10a");
}

/// Dials and expects the host to reject with `expected`.
async fn rejected(host: &net_iroh::Node, dialer: &net_iroh::Node, expected: TrustError) {
    let (dial, at_host) = link(dialer, host).await;
    match at_host {
        Incoming::Rejected {
            error: HandshakeError::Untrusted(e),
            ..
        } => assert_eq!(e, expected),
        other => panic!("expected rejection, got {other:?}"),
    }
    assert_eq!(
        dial.unwrap_err(),
        HandshakeError::Refused(CloseReason::Untrusted)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_from_another_root_is_rejected() {
    let w = world().await;
    let host = host(&w).await;
    let forger = Ring::new(2);
    let fake_admin = forger.admin(secret(ADMIN), "Pixel 10a");
    let fake = node(
        fake_admin.secret,
        Chain::Admin(fake_admin.cert.clone()),
        &[],
        forger.trust(),
    )
    .await;
    rejected(&host, &fake, TrustError::AdminSignature).await;

    // A device certificate it signs fails the same way.
    let fake_phone = forger
        .device(&fake_admin, DeviceRole::Client, secret(PHONE), "x")
        .await;
    let fake = node(
        secret(PHONE),
        Chain::Device(fake_admin.cert, fake_phone),
        &[],
        forger.trust(),
    )
    .await;
    rejected(&host, &fake, TrustError::AdminSignature).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_certificate_from_another_admin_is_rejected() {
    let w = world().await;
    let host = host(&w).await;
    let other = w.ring.admin(secret(40), "other admin");
    let phone = w
        .ring
        .device(&other, DeviceRole::Client, secret(PHONE), "tablet")
        .await;

    // Presented under the wrong Admin.
    let swapped = node(
        secret(PHONE),
        Chain::Device(w.admin.cert.clone(), phone.clone()),
        &[],
        w.ring.trust(),
    )
    .await;
    rejected(
        &host,
        &swapped,
        TrustError::WrongIssuer {
            issuer: other.cert.cert_id,
            admin: w.admin.cert.cert_id,
        },
    )
    .await;

    // Issuer field rewritten to match, so the signature no longer holds.
    let mut forged = phone;
    forged.issuer = w.admin.cert.cert_id;
    let forged = node(
        secret(PHONE),
        Chain::Device(w.admin.cert.clone(), forged),
        &[],
        w.ring.trust(),
    )
    .await;
    rejected(&host, &forged, TrustError::DeviceSignature).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stolen_certificate_is_useless_without_its_key() {
    let w = world().await;
    let host = host(&w).await;
    // The thief presents the phone's genuine chain from its own key.
    let thief = raw_endpoint(secret(99), Vec::new()).await;
    let conn = raw_dial(&thief, &host).await;
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    let hello = Hello {
        schema_hash: core_schema::SCHEMA_HASH,
        build_version: version(),
        certs: w.phone.to_slots(),
    };
    send.write_all(&hello.encode()).await.unwrap();
    match incoming(&host).await {
        Incoming::Rejected {
            error: HandshakeError::Untrusted(TrustError::KeyMismatch),
            remote,
        } => assert_eq!(remote, Some(DeviceId(public(secret(99))))),
        other => panic!("expected KeyMismatch, got {other:?}"),
    }
    assert_close(&conn, CloseReason::Untrusted).await;
}

async fn assert_close(conn: &iroh::endpoint::Connection, reason: CloseReason) {
    let error = tokio::time::timeout(QUICK, conn.closed()).await.unwrap();
    assert_eq!(close_reason(&error), Some(reason));
}

#[tokio::test(flavor = "multi_thread")]
async fn illegal_chain_lengths_and_roles_are_rejected() {
    let w = world().await;
    let host = host(&w).await;

    // Chain length 3 does not even parse as a Hello.
    let raw = raw_endpoint(secret(PHONE), Vec::new()).await;
    let conn = raw_dial(&raw, &host).await;
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    let mut bytes = Hello {
        schema_hash: core_schema::SCHEMA_HASH,
        build_version: version(),
        certs: w.phone.to_slots(),
    }
    .encode();
    bytes[4 + 32 + 2 + version().as_str().len()] = 3;
    send.write_all(&bytes).await.unwrap();
    assert!(matches!(
        incoming(&host).await,
        Incoming::Rejected {
            error: HandshakeError::Protocol(_),
            ..
        }
    ));
    assert_close(&conn, CloseReason::Protocol).await;

    // Two slots holding Admin certificates: right length, wrong formats.
    let conn = raw_dial(&raw, &host).await;
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    let Chain::Device(admin, _) = &w.phone else {
        unreachable!()
    };
    let hello = Hello {
        schema_hash: core_schema::SCHEMA_HASH,
        build_version: version(),
        certs: CertSlots::Two(admin.encode(), admin.encode()),
    };
    send.write_all(&hello.encode()).await.unwrap();
    assert!(matches!(
        incoming(&host).await,
        Incoming::Rejected {
            error: HandshakeError::Protocol(_),
            ..
        }
    ));

    // A host certificate may not dial in as a client.
    let impostor_cert = w
        .ring
        .device(&w.admin, DeviceRole::Host, secret(PHONE), "h")
        .await;
    let impostor = node(
        secret(PHONE),
        Chain::Device(w.admin.cert.clone(), impostor_cert),
        &[],
        w.ring.trust(),
    )
    .await;
    rejected(&host, &impostor, TrustError::RoleNotAllowed(PeerRole::Host)).await;

    // And a client certificate is not a host to the phone.
    let fake_host = node(
        secret(HOST),
        w.phone_as(HOST).await,
        HOST_ACCEPTS,
        w.ring.trust(),
    )
    .await;
    let phone = node(secret(PHONE), w.phone.clone(), &[], w.ring.trust()).await;
    let (dial, at_fake) = link(&phone, &fake_host).await;
    assert_eq!(
        dial.unwrap_err(),
        HandshakeError::Untrusted(TrustError::RoleNotAllowed(PeerRole::Client))
    );
    assert!(matches!(
        at_fake,
        Incoming::Rejected {
            error: HandshakeError::Refused(CloseReason::Untrusted),
            ..
        }
    ));
}

impl World {
    /// A client certificate for the key `secret(n)`.
    async fn phone_as(&self, n: u8) -> Chain {
        let cert = self
            .ring
            .device(&self.admin, DeviceRole::Client, secret(n), "c")
            .await;
        Chain::Device(self.admin.cert.clone(), cert)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_admin_and_its_devices_are_rejected() {
    let w = world().await;
    let mut crl = Crl::default();
    crl.insert(w.ring.root.revoke(w.admin.cert.cert_id, NOW))
        .unwrap();
    let mut trust = w.ring.trust();
    trust.merge(&crl, &[]).unwrap();

    // The host's own chain hangs off the revoked Admin too; trust it via a
    // second Admin so only the dialers are affected.
    let admin2 = w.ring.admin(secret(41), "second admin");
    let host_cert = w
        .ring
        .device(&admin2, DeviceRole::Host, secret(HOST), "workstation")
        .await;
    let host = node(
        secret(HOST),
        Chain::Device(admin2.cert, host_cert),
        HOST_ACCEPTS,
        trust,
    )
    .await;

    let admin = node(
        w.admin.secret,
        Chain::Admin(w.admin.cert.clone()),
        &[],
        w.ring.trust(),
    )
    .await;
    rejected(&host, &admin, TrustError::AdminRevoked).await;
    let phone = node(secret(PHONE), w.phone.clone(), &[], w.ring.trust()).await;
    rejected(&host, &phone, TrustError::AdminRevoked).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revocation_disconnects_within_a_second_and_blocks_reconnecting() {
    let w = world().await;
    let host = host(&w).await;
    let phone = node(secret(PHONE), w.phone.clone(), &[], w.ring.trust()).await;
    let (to_host, at_host) = link_ok(&phone, &host).await;
    let to_host = to_host.unwrap();
    // A stream in use when the revocation lands.
    let mut live = to_host.open(Channel::Live).await.unwrap();
    let (_, mut live_at_host) = at_host.accept().await.unwrap();
    live.send(b"tick".to_vec()).await.unwrap();
    assert_eq!(live_at_host.recv().await.unwrap(), Some(b"tick".to_vec()));

    let Chain::Device(_, phone_cert) = &w.phone else {
        unreachable!()
    };
    let entry = revoke_device(&w.admin.signer, &w.admin.cert, phone_cert.cert_id, NOW)
        .await
        .unwrap();
    let mut crl = Crl::default();
    crl.insert(entry).unwrap();

    let started = Instant::now();
    let merged = host
        .merge_crl(&crl, std::slice::from_ref(&w.admin.cert))
        .unwrap();
    assert_eq!(merged.new, 1);
    assert_eq!(merged.revoked.len(), 1);
    assert_eq!(merged.revoked[0].device, DeviceId(public(secret(PHONE))));
    // The same list again changes nothing.
    let again = host
        .merge_crl(&crl, std::slice::from_ref(&w.admin.cert))
        .unwrap();
    assert_eq!(again, net_iroh::Merged::default());
    let ended = tokio::time::timeout(QUICK, to_host.closed()).await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(ended, Ended::ByPeer(CloseReason::Revoked));
    assert!(elapsed.as_millis() < 1000, "kicked after {elapsed:?}");
    assert!(live.recv().await.is_err() || live.recv().await == Ok(None));
    assert_eq!(at_host.closed().await, Ended::Locally);

    // Reconnecting fails at the handshake from now on.
    rejected(&host, &phone, TrustError::DeviceRevoked).await;
    // The revocation is in the state the caller persists.
    assert_eq!(host.trust().crl().entries_for(phone_cert.cert_id).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_cannot_revoke_what_it_did_not_issue() {
    let w = world().await;
    let host = host(&w).await;
    let other = w.ring.admin(secret(40), "other admin");
    let Chain::Device(_, phone_cert) = &w.phone else {
        unreachable!()
    };
    let mut crl = Crl::default();
    crl.insert(
        revoke_device(&other.signer, &other.cert, phone_cert.cert_id, NOW)
            .await
            .unwrap(),
    )
    .unwrap();
    crl.insert(
        revoke_device(&other.signer, &other.cert, w.admin.cert.cert_id, NOW)
            .await
            .unwrap(),
    )
    .unwrap();
    let merged = host
        .merge_crl(&crl, std::slice::from_ref(&other.cert))
        .unwrap();
    assert_eq!(merged.new, 2);
    assert_eq!(merged.revoked, []);

    let phone = node(secret(PHONE), w.phone.clone(), &[], w.ring.trust()).await;
    let (dial, at_host) = link_ok(&phone, &host).await;
    dial.unwrap();
    assert_eq!(at_host.peer().role, PeerRole::Client);

    // Entries whose signature does not verify are refused, all or nothing.
    let mut bad = Crl::default();
    let mut entry = revoke_device(&w.admin.signer, &w.admin.cert, phone_cert.cert_id, NOW)
        .await
        .unwrap();
    entry.revoked_at.0 += 1;
    bad.insert(entry).unwrap();
    assert!(matches!(
        host.merge_crl(&bad, &[]),
        Err(TrustError::EntrySignature { .. })
    ));
    // Unknown issuers cannot be checked and are refused too.
    let stranger = w.ring.admin(secret(42), "stranger");
    let mut unknown = Crl::default();
    unknown
        .insert(
            revoke_device(&stranger.signer, &stranger.cert, phone_cert.cert_id, NOW)
                .await
                .unwrap(),
        )
        .unwrap();
    assert!(matches!(
        host.merge_crl(&unknown, &[]),
        Err(TrustError::UnknownIssuer { .. })
    ));
    // The two ineffective entries are kept, the bad ones were not added.
    assert_eq!(host.trust().crl().entries().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_mismatch_is_reported_with_the_peer_build() {
    let w = world().await;
    let host = host(&w).await;

    // A dialer from another schema gets a Reject naming the host's build.
    let raw = raw_endpoint(secret(PHONE), Vec::new()).await;
    let conn = raw_dial(&raw, &host).await;
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let mut hello = Hello {
        schema_hash: core_schema::SCHEMA_HASH,
        build_version: core_schema::frozen::hello::BuildVersion::new("9.9.9-other").unwrap(),
        certs: w.phone.to_slots(),
    };
    hello.schema_hash[0] ^= 1;
    send.write_all(&hello.encode()).await.unwrap();
    let reply = recv.read_to_end(MAX_HELLO_LEN).await.unwrap();
    assert!(reply.starts_with(&REJECT_MAGIC));
    let Ok(Partial::Complete(reject, _)) = Reject::decode_partial(&reply) else {
        panic!("not a Reject")
    };
    assert_eq!(reject.build_version, version());
    match incoming(&host).await {
        Incoming::Rejected {
            error: HandshakeError::VersionMismatch { peer_version },
            ..
        } => assert_eq!(peer_version, "9.9.9-other"),
        other => panic!("expected VersionMismatch, got {other:?}"),
    }
    conn.close(
        iroh::endpoint::VarInt::from_u32(CloseReason::VersionMismatch.code()),
        b"",
    );

    // A dialer reaching a host from another schema learns the host's build.
    let other_host = raw_endpoint(secret(HOST), vec![core_schema::net::ALPN.to_vec()]).await;
    let other_addr = raw_addr(&other_host);
    let serve = tokio::spawn(async move {
        let conn = other_host.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let mut buf = [0; 64];
        let _ = recv.read(&mut buf).await.unwrap();
        let reject = Reject {
            reason: core_schema::frozen::hello::RejectReason::VersionMismatch,
            build_version: core_schema::frozen::hello::BuildVersion::new("2.0.0").unwrap(),
        };
        send.write_all(&reject.encode()).await.unwrap();
        send.finish().unwrap();
        conn.closed().await
    });
    let phone = node(secret(PHONE), w.phone.clone(), &[], w.ring.trust()).await;
    assert_eq!(
        phone.connect(&other_addr, DIALS_HOST).await.unwrap_err(),
        HandshakeError::VersionMismatch {
            peer_version: "2.0.0".to_owned()
        }
    );
    let closed = serve.await.unwrap();
    assert_eq!(close_reason(&closed), Some(CloseReason::VersionMismatch));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_refuses_a_chain_for_another_key() {
    let w = world().await;
    let err = net_iroh::Node::bind(config(secret(77), w.phone.clone(), &[]), w.ring.trust())
        .await
        .unwrap_err();
    assert!(matches!(err, net_iroh::NodeError::ChainKeyMismatch));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_dialer_times_out_without_blocking_others() {
    let w = world().await;
    let host = host(&w).await;
    let silent = raw_endpoint(secret(98), Vec::new()).await;
    let _conn = raw_dial(&silent, &host).await;
    // Meanwhile a real phone connects at once.
    let phone = node(secret(PHONE), w.phone.clone(), &[], w.ring.trust()).await;
    let (dial, at_host) = link_ok(&phone, &host).await;
    dial.unwrap();
    assert_eq!(at_host.peer().role, PeerRole::Client);
}
