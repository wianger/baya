//! A real `TcpLink` (net-tailscale over loopback, a fake LocalAPI) meets
//! the same `Transport` contract as the in-memory one.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use core_schema::control::PeerRole;
use core_schema::ids::DeviceId;
use net_tailscale::fake::{FakeNode, FakeTailnet};
use net_tailscale::{COCKPIT_PORT, DialOptions, LinkConfig, Tailnet, TailnetConfig};

#[tokio::test]
async fn a_tcp_link_meets_the_transport_contract() {
    // 127.0.201.x: away from every other test's addresses.
    let host_ip = IpAddr::V4(Ipv4Addr::new(127, 0, 201, 1));
    let phone_ip = IpAddr::V4(Ipv4Addr::new(127, 0, 201, 2));
    let net = FakeTailnet::new();
    net.upsert(FakeNode::new("Hc", host_ip, 9).tagged("tag:cockpit-host"));
    net.upsert(FakeNode::new("Pc", phone_ip, 1));
    let config = TailnetConfig {
        users: vec![1],
        host_tag: "tag:cockpit-host".to_owned(),
        push_tag: "tag:cockpit-push".to_owned(),
        localapi: String::new(),
    };
    let host = Tailnet::start_fake(&net, "Hc", config, PeerRole::Host, LinkConfig::default())
        .await
        .unwrap();
    let mut listener = host
        .listen(COCKPIT_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let options = DialOptions {
        bind: Some(phone_ip),
        link: LinkConfig::default(),
    };
    let (phone, accepted) = tokio::join!(
        net_tailscale::dial(SocketAddr::new(host_ip, COCKPIT_PORT), &options),
        listener.accept()
    );
    let (host_side, _) = accepted.unwrap();
    testkit::contract::transport(
        &phone.unwrap(),
        &host_side,
        DeviceId::from_static("Pc"),
        DeviceId::from_static("Hc"),
    )
    .await;
}
