//! Enrolling a host: the Admin scans its ticket, issues its certificate with
//! the hardware key, and the host comes up trusting the Ring.

mod common;

use common::*;
use core_schema::frozen::cert::{DeviceRole, Label};
use core_schema::frozen::crl::Crl;
use core_schema::frozen::hello::Chain;
use core_schema::ids::DeviceId;
use core_schema::net::{EnrollOffer, EnrollReply, EnrollTicket};
use net_iroh::{
    EnrollError, EnrollListener, Network, Node, PeerRole, issue_device, revoke_device,
    ticket_from_text, ticket_to_text,
};

const HOST: u8 = 10;
const ADMIN: u8 = 30;
const TOKEN: [u8; 32] = [0xab; 32];

async fn listener() -> EnrollListener {
    EnrollListener::bind(
        secret(HOST),
        TOKEN,
        "workstation".to_owned(),
        version(),
        &Network::loopback(),
    )
    .await
    .unwrap()
}

async fn offer(ring: &Ring, admin: &Admin, ticket: &EnrollTicket, token: [u8; 32]) -> EnrollOffer {
    let host_cert = issue_device(
        &admin.signer,
        &admin.cert,
        ring.cert_id(),
        DeviceRole::Host,
        NOW,
        ticket.host,
        Label::new(&ticket.label).unwrap(),
    )
    .await
    .unwrap();
    EnrollOffer {
        token,
        root_key: ring.root.public(),
        host_cert: host_cert.encode(),
        crl: Crl::default().encode(),
        issuers: Vec::new(),
    }
}

async fn admin_node(ring: &Ring, admin: &Admin) -> Node {
    node(
        admin.secret,
        Chain::Admin(admin.cert.clone()),
        &[],
        ring.trust(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_enrolls_a_host_which_then_accepts_it() {
    let ring = Ring::new(1);
    let admin = ring.admin(secret(ADMIN), "Pixel 10a");
    let mut listener = listener().await;
    // The ticket survives its text (QR) form.
    let ticket = ticket_from_text(&ticket_to_text(&listener.ticket().await)).unwrap();
    assert_eq!(ticket.host, public(secret(HOST)));
    assert_eq!(ticket.label, "workstation");

    let admin_node = admin_node(&ring, &admin).await;

    // A wrong token is refused and the listener keeps waiting.
    let wrong = offer(&ring, &admin, &ticket, [0; 32]).await;
    let (sent, outcome) = tokio::join!(admin_node.enroll(&ticket, &wrong), listener.next());
    assert_eq!(sent, Err(EnrollError::Refused(EnrollReply::BadToken)));
    assert_eq!(
        outcome.unwrap_err(),
        EnrollError::RefusedAdmin(EnrollReply::BadToken)
    );

    let good = offer(&ring, &admin, &ticket, TOKEN).await;
    let root = ring.root.public();
    // The Admin hears `Accepted` only once the host runs its node, on the
    // same endpoint, so it can dial at once.
    let host_up = async move {
        let enrolled = listener.next().await.unwrap();
        assert_eq!(enrolled.ring.root(), root);
        listener
            .into_node(enrolled, vec![PeerRole::Admin, PeerRole::Client])
            .await
            .unwrap()
    };
    let (sent, host) = tokio::join!(admin_node.enroll(&ticket, &good), host_up);
    sent.unwrap();
    let direct: Vec<String> = host.addr().direct.iter().map(ToString::to_string).collect();
    assert_eq!(direct, ticket.direct);
    let (dial, at_host) = link_ok(&admin_node, &host).await;
    assert_eq!(dial.unwrap().peer().label, "workstation");
    assert_eq!(at_host.peer().device, DeviceId(admin.cert.node_key));
}

async fn attempt(
    admin_node: &Node,
    listener: &mut EnrollListener,
    ticket: &EnrollTicket,
    offer: &EnrollOffer,
) -> EnrollReply {
    let (sent, outcome) = tokio::join!(admin_node.enroll(ticket, offer), listener.next());
    let Err(EnrollError::Refused(reply)) = sent else {
        panic!("expected a refusal, got {sent:?}")
    };
    assert_eq!(outcome.unwrap_err(), EnrollError::RefusedAdmin(reply));
    reply
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_refuses_offers_it_cannot_trust() {
    let ring = Ring::new(1);
    let admin = ring.admin(secret(ADMIN), "Pixel 10a");
    let mut listener = listener().await;
    let ticket = listener.ticket().await;
    let admin_node = admin_node(&ring, &admin).await;

    // A Root that did not sign the Admin.
    let mut other_root = offer(&ring, &admin, &ticket, TOKEN).await;
    other_root.root_key = Ring::new(2).root.public();
    assert_eq!(
        attempt(&admin_node, &mut listener, &ticket, &other_root).await,
        EnrollReply::UntrustedAdmin
    );

    // A certificate for another host key.
    let mut elsewhere = ticket.clone();
    elsewhere.host = public(secret(11));
    let wrong_host = offer(&ring, &admin, &elsewhere, TOKEN).await;
    assert_eq!(
        attempt(&admin_node, &mut listener, &ticket, &wrong_host).await,
        EnrollReply::BadHostCert
    );

    // A client certificate instead of a host certificate.
    let mut client = offer(&ring, &admin, &ticket, TOKEN).await;
    client.host_cert = issue_device(
        &admin.signer,
        &admin.cert,
        ring.cert_id(),
        DeviceRole::Client,
        NOW,
        ticket.host,
        Label::new("x").unwrap(),
    )
    .await
    .unwrap()
    .encode();
    assert_eq!(
        attempt(&admin_node, &mut listener, &ticket, &client).await,
        EnrollReply::BadHostCert
    );

    // A CRL entry whose signer is not supplied.
    let mut unverifiable = offer(&ring, &admin, &ticket, TOKEN).await;
    let other = ring.admin(secret(40), "other");
    let mut crl = Crl::default();
    crl.insert(
        revoke_device(&other.signer, &other.cert, ring.cert_id(), NOW)
            .await
            .unwrap(),
    )
    .unwrap();
    unverifiable.crl = crl.encode();
    assert_eq!(
        attempt(&admin_node, &mut listener, &ticket, &unverifiable).await,
        EnrollReply::BadCrl
    );

    // An Admin the offered CRL itself revokes.
    let mut revoked = offer(&ring, &admin, &ticket, TOKEN).await;
    let mut crl = Crl::default();
    crl.insert(ring.root.revoke(admin.cert.cert_id, NOW))
        .unwrap();
    revoked.crl = crl.encode();
    assert_eq!(
        attempt(&admin_node, &mut listener, &ticket, &revoked).await,
        EnrollReply::UntrustedAdmin
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_enrollment_is_never_reported_as_accepted() {
    let ring = Ring::new(1);
    let admin = ring.admin(secret(ADMIN), "Pixel 10a");
    let mut listener = listener().await;
    let ticket = listener.ticket().await;
    let admin_node = admin_node(&ring, &admin).await;
    let good = offer(&ring, &admin, &ticket, TOKEN).await;
    // The host validates the offer, then fails to persist it.
    let (sent, ()) = tokio::join!(admin_node.enroll(&ticket, &good), async {
        drop(listener.next().await.unwrap());
    });
    assert!(
        matches!(sent, Err(EnrollError::Connection(_))),
        "got {sent:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_admin_enrolls_and_tickets_are_strict() {
    let ring = Ring::new(1);
    let admin = ring.admin(secret(ADMIN), "Pixel 10a");
    let phone_cert = ring
        .device(&admin, DeviceRole::Client, secret(20), "tablet")
        .await;
    let phone = node(
        secret(20),
        Chain::Device(admin.cert.clone(), phone_cert),
        &[],
        ring.trust(),
    )
    .await;
    let listener = listener().await;
    let ticket = listener.ticket().await;
    let offer = offer(&ring, &admin, &ticket, TOKEN).await;
    assert_eq!(
        phone.enroll(&ticket, &offer).await,
        Err(EnrollError::NotAdmin)
    );

    assert!(ticket_from_text("cockpit-enroll:zz").is_err());
    assert!(ticket_from_text("enroll:00").is_err());
    let text = ticket_to_text(&ticket);
    assert!(ticket_from_text(&text[..text.len() - 2]).is_err());
    assert!(ticket_from_text(&text.to_uppercase()).is_err());
}
