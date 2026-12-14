//! Links over a fake Tailnet on loopback. Every test has its own
//! `127.0.<n>.x` addresses, so tests run side by side on the real ports.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use core_ports::{Duplex as _, LinkEnd, PathKind, PortError, Transport as _};
use core_schema::codec;
use core_schema::control::PeerRole;
use core_schema::net::{Channel, ChannelBind, CloseReason, ConnEpoch, LinkKind};
use tokio::io::AsyncReadExt as _;
use tokio::net::{TcpListener, TcpStream};

use crate::dial::connect;
use crate::fake::{FakeNode, FakeTailnet};
use crate::link::{LinkConfig, TcpLink};
use crate::wire::{self, Wire};
use crate::{COLLIE_PORT, DialError, DialOptions, Tailnet, TailnetConfig};

const HOST_TAG: &str = "tag:collie-host";

fn ip(net: u8, host: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(127, 0, net, host))
}

fn config() -> TailnetConfig {
    TailnetConfig {
        users: vec![1],
        host_tag: HOST_TAG.to_owned(),
        localapi: String::new(),
    }
}

fn quick() -> LinkConfig {
    LinkConfig {
        heartbeat: Duration::from_millis(200),
        heartbeat_timeout: Duration::from_millis(300),
        group_timeout: Duration::from_millis(500),
        connect_timeout: Duration::from_secs(5),
    }
}

/// A fake Tailnet with a host `H<net>` at `.1` and a phone `P<net>` at `.2`.
struct World {
    net: FakeTailnet,
    host: Tailnet,
    host_addr: SocketAddr,
    phone_ip: IpAddr,
}

impl World {
    async fn new(n: u8) -> Self {
        let net = FakeTailnet::new();
        net.upsert(FakeNode::new(&format!("H{n}"), ip(n, 1), 99).tagged(HOST_TAG));
        net.upsert(FakeNode::new(&format!("P{n}"), ip(n, 2), 1));
        let host = Tailnet::start_fake(&net, &format!("H{n}"), config(), PeerRole::Host, quick())
            .await
            .unwrap();
        Self {
            net,
            host,
            host_addr: SocketAddr::new(ip(n, 1), COLLIE_PORT),
            phone_ip: ip(n, 2),
        }
    }

    async fn phone_dial(&self) -> Result<TcpLink, DialError> {
        crate::dial(
            self.host_addr,
            &DialOptions {
                bind: Some(self.phone_ip),
                link: quick(),
            },
        )
        .await
    }
}

async fn within<T>(what: &str, f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), f)
        .await
        .unwrap_or_else(|_| panic!("{what} timed out"))
}

#[tokio::test]
async fn four_channels_form_one_link() {
    let w = World::new(1).await;
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client, PeerRole::Host])
        .await
        .unwrap();
    let (phone, accepted) = tokio::join!(w.phone_dial(), listener.accept());
    let phone = phone.unwrap();
    let (host, peer) = accepted.unwrap();
    assert_eq!(phone.remote().as_str(), "H1");
    assert_eq!(host.remote().as_str(), "P1");
    assert_eq!(peer.role, PeerRole::Client);
    assert_eq!(phone.conn_epoch(), host.conn_epoch());
    assert_eq!(host.path().kind, Some(PathKind::Direct));
    assert_eq!(phone.path().kind, None, "a phone cannot ask the network");

    for (i, channel) in Channel::ALL.into_iter().enumerate() {
        let mut out = phone.take(channel).unwrap();
        let mut inbound = host.take(channel).unwrap();
        out.send(vec![u8::try_from(i).unwrap(); 3]).await.unwrap();
        assert_eq!(
            within("frame", inbound.recv()).await.unwrap(),
            Some(vec![u8::try_from(i).unwrap(); 3])
        );
        inbound.send(b"back".to_vec()).await.unwrap();
        assert_eq!(
            within("reply", out.recv()).await.unwrap(),
            Some(b"back".to_vec())
        );
        assert!(matches!(phone.take(channel), Err(PortError::Refused(_))));
        if channel != Channel::Control {
            out.finish().await.unwrap();
            assert_eq!(within("fin", inbound.recv()).await.unwrap(), None);
        }
    }
    // A heartbeat has gone round.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(phone.path().rtt.is_some() && host.path().rtt.is_some());
    // Finishing a substream did not end the link.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!host.shared().ended());
}

#[tokio::test]
async fn hosts_link_over_control_alone_without_waiting_for_more() {
    let w = World::new(15).await;
    w.net
        .upsert(FakeNode::new("G15", ip(15, 3), 99).tagged(HOST_TAG));
    let other = Tailnet::start_fake(&w.net, "G15", config(), PeerRole::Host, quick())
        .await
        .unwrap();
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client, PeerRole::Host])
        .await
        .unwrap();
    let started = tokio::time::Instant::now();
    let (outbound, accepted) = tokio::join!(other.dial(w.host_addr), listener.accept());
    let (dialer, peer) = outbound.unwrap();
    let (acceptor, from) = accepted.unwrap();
    assert!(
        started.elapsed() < quick().group_timeout,
        "a Control-only link is complete with its Primary"
    );
    assert_eq!((peer.role, from.role), (PeerRole::Host, PeerRole::Host));
    for link in [&dialer, &acceptor] {
        for channel in [Channel::Live, Channel::Terminal, Channel::Bulk] {
            assert!(matches!(link.take(channel), Err(PortError::Refused(_))));
        }
    }
    let mut out = dialer.take(Channel::Control).unwrap();
    let mut inbound = acceptor.take(Channel::Control).unwrap();
    out.send(b"hi".to_vec()).await.unwrap();
    assert_eq!(
        within("frame", inbound.recv()).await.unwrap(),
        Some(b"hi".to_vec())
    );
    // The heartbeat keeps it, alone.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!acceptor.shared().ended() && !dialer.shared().ended());
}

#[tokio::test]
async fn closing_ends_all_four_at_once() {
    let w = World::new(2).await;
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let (phone, accepted) = tokio::join!(w.phone_dial(), listener.accept());
    let phone = phone.unwrap();
    let (host, _) = accepted.unwrap();
    let mut streams: Vec<_> = Channel::ALL
        .into_iter()
        .map(|c| phone.take(c).unwrap())
        .collect();
    host.close(CloseReason::Unauthorized);
    assert_eq!(
        within("end", phone.ended()).await,
        LinkEnd::ClosedByPeer(CloseReason::Unauthorized)
    );
    assert_eq!(
        within("end", host.ended()).await,
        LinkEnd::Closed(CloseReason::Unauthorized)
    );
    for stream in &mut streams {
        assert_eq!(within("recv", stream.recv()).await, Err(PortError::Closed));
        assert_eq!(stream.send(vec![1]).await, Err(PortError::Closed));
    }
}

/// Four raw connections bound as one link, the other ends kept raw.
async fn raw_group(n: u8, config: LinkConfig) -> (TcpLink, Vec<TcpStream>) {
    let listener = TcpListener::bind(SocketAddr::new(ip(n, 1), 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let mut ours = Vec::new();
    let mut theirs = Vec::new();
    for _ in 0..4 {
        let (a, b) = tokio::join!(TcpStream::connect(addr), listener.accept());
        ours.push(a.unwrap());
        theirs.push(b.unwrap().0);
    }
    let id = core_schema::ids::DeviceId::from_static("raw");
    (
        TcpLink::start(id, ConnEpoch(1), LinkKind::ClientHost, ours, config),
        theirs,
    )
}

async fn all_closed(raw: &mut [TcpStream]) {
    for stream in raw {
        let mut buf = vec![0; 64];
        loop {
            match within("socket close", stream.read(&mut buf)).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }
}

#[tokio::test]
async fn an_unanswered_ping_loses_the_whole_link() {
    let (link, mut raw) = raw_group(3, quick()).await;
    let started = Instant::now();
    assert_eq!(within("end", link.ended()).await, LinkEnd::Lost);
    assert!(started.elapsed() < Duration::from_secs(2));
    all_closed(&mut raw).await;
}

#[tokio::test]
async fn any_connection_ending_unannounced_loses_the_whole_link() {
    let (link, mut raw) = raw_group(4, LinkConfig::default()).await;
    // Bulk ends without saying so: its peer is gone.
    drop(raw.pop());
    assert_eq!(within("end", link.ended()).await, LinkEnd::Lost);
    all_closed(&mut raw).await;
}

#[tokio::test]
async fn control_ending_without_a_close_marker_is_lost() {
    let (link, mut raw) = raw_group(5, LinkConfig::default()).await;
    raw.remove(0);
    assert_eq!(within("end", link.ended()).await, LinkEnd::Lost);
    all_closed(&mut raw).await;
}

#[tokio::test]
async fn outsiders_are_refused() {
    let w = World::new(6).await;
    let _listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let phone = "P6";
    for (why, change) in [
        (
            "shared in",
            Box::new(|n: &mut FakeNode| n.shared_in = true) as Box<dyn Fn(&mut FakeNode)>,
        ),
        ("another user", Box::new(|n: &mut FakeNode| n.user = 2)),
        (
            "another tag",
            Box::new(|n: &mut FakeNode| n.tags = vec!["tag:other".to_owned()]),
        ),
        ("expired", Box::new(|n: &mut FakeNode| n.expired = true)),
    ] {
        w.net.update(phone, |n| {
            *n = FakeNode::new(phone, w.phone_ip, 1);
            change(n);
        });
        match w.phone_dial().await {
            Err(DialError::Refused(CloseReason::Unauthorized)) => {}
            other => panic!("{why}: {other:?}"),
        }
    }
    // Not a node at all.
    w.net.remove(phone);
    assert!(matches!(
        w.phone_dial().await,
        Err(DialError::Refused(CloseReason::Unauthorized))
    ));
    // A host only accepts the roles it listens for.
    w.net
        .upsert(FakeNode::new(phone, w.phone_ip, 1).tagged(HOST_TAG));
    assert!(matches!(
        w.phone_dial().await,
        Err(DialError::Refused(CloseReason::Unauthorized))
    ));
}

#[tokio::test]
async fn a_version_mismatch_names_the_other_build() {
    let w = World::new(7).await;
    let _listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    match connect(w.host_addr, Some(w.phone_ip), &[0xee; 32], true).await {
        Err(DialError::VersionMismatch { peer }) => assert_eq!(peer, env!("CARGO_PKG_VERSION")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_incomplete_group_is_closed() {
    let w = World::new(8).await;
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let hash = &core_schema::WIRE_HASH;
    let mut control = connect(w.host_addr, Some(w.phone_ip), hash, true)
        .await
        .unwrap();
    wire::write_frame(&mut control, &codec::encode(&ChannelBind::Primary))
        .await
        .unwrap();
    let Some(Wire::Frame(ready)) = wire::read(&mut control).await.unwrap() else {
        panic!("no PrimaryReady");
    };
    let ready: core_schema::net::PrimaryReady = codec::decode(&ready).unwrap();
    let bind = |channel| {
        codec::encode(&ChannelBind::Secondary {
            conn_epoch: ready.conn_epoch,
            channel,
        })
    };
    let mut live = connect(w.host_addr, Some(w.phone_ip), hash, true)
        .await
        .unwrap();
    wire::write_frame(&mut live, &bind(Channel::Live))
        .await
        .unwrap();
    // A second Live and a Control as secondary do not belong.
    for channel in [Channel::Live, Channel::Control] {
        let mut extra = connect(w.host_addr, Some(w.phone_ip), hash, true)
            .await
            .unwrap();
        wire::write_frame(&mut extra, &bind(channel)).await.unwrap();
        assert_eq!(
            within("refusal", wire::read(&mut extra)).await.unwrap(),
            Some(Wire::Close(CloseReason::Protocol)),
            "{channel:?}"
        );
    }
    // Terminal and Bulk never come: the whole group is closed.
    for conn in [&mut control, &mut live] {
        assert_eq!(
            within("group timeout", wire::read(conn)).await.unwrap(),
            Some(Wire::Close(CloseReason::Protocol))
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err(),
        "nothing was reported"
    );
}

#[tokio::test]
async fn a_removed_peer_is_kicked_within_a_second() {
    let w = World::new(9).await;
    let mut roster = w.host.roster();
    assert!(roster.borrow().peers.keys().any(|id| id.as_str() == "P9"));
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let (phone, accepted) = tokio::join!(w.phone_dial(), listener.accept());
    let phone = phone.unwrap();
    let (host, _) = accepted.unwrap();
    let started = Instant::now();
    w.net.remove("P9");
    assert_eq!(
        within("kick", phone.ended()).await,
        LinkEnd::ClosedByPeer(CloseReason::Removed)
    );
    assert_eq!(host.ended().await, LinkEnd::Closed(CloseReason::Removed));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    within(
        "roster",
        roster.wait_for(|r| r.peers.keys().all(|id| id.as_str() != "P9")),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn losing_the_role_kicks_too() {
    let w = World::new(10).await;
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let (phone, accepted) = tokio::join!(w.phone_dial(), listener.accept());
    let phone = phone.unwrap();
    let _host = accepted.unwrap();
    w.net.update("P10", |n| n.shared_in = true);
    assert_eq!(
        within("kick", phone.ended()).await,
        LinkEnd::ClosedByPeer(CloseReason::Removed)
    );
}

#[tokio::test]
async fn the_path_follows_the_network() {
    let w = World::new(11).await;
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let (phone, accepted) = tokio::join!(w.phone_dial(), listener.accept());
    let _phone = phone.unwrap();
    let (host, _) = accepted.unwrap();
    assert_eq!(host.path().kind, Some(PathKind::Direct));
    w.net.update("P11", |n| n.cur_addr.clear());
    within("relay path", async {
        while host.path().kind
            != Some(PathKind::Relay {
                region: "tok".to_owned(),
            })
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn bulk_traffic_does_not_hold_up_control_or_terminal() {
    let w = World::new(12).await;
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let (phone, accepted) = tokio::join!(w.phone_dial(), listener.accept());
    let phone = phone.unwrap();
    let (host, _) = accepted.unwrap();
    let mut bulk_out = host.take(Channel::Bulk).unwrap();
    let mut bulk_in = phone.take(Channel::Bulk).unwrap();
    // 256 MiB, which the reader takes slowly.
    let blob = tokio::spawn(async move {
        for _ in 0..32 {
            bulk_out.send(vec![0x5a; 8 << 20]).await.unwrap();
        }
        bulk_out.finish().await.unwrap();
    });
    let drain = tokio::spawn(async move {
        let mut total = 0;
        while let Some(frame) = bulk_in.recv().await.unwrap() {
            total += frame.len();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        total
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    for channel in [Channel::Control, Channel::Terminal] {
        let mut ask = phone.take(channel).unwrap();
        let mut answer = host.take(channel).unwrap();
        let mut worst = Duration::ZERO;
        for _ in 0..20 {
            let sent = Instant::now();
            ask.send(vec![1; 64]).await.unwrap();
            within("echo", answer.recv()).await.unwrap().unwrap();
            answer.send(vec![2; 64]).await.unwrap();
            within("echo", ask.recv()).await.unwrap().unwrap();
            worst = worst.max(sent.elapsed());
        }
        assert!(!blob.is_finished(), "the blob was still in flight");
        assert!(worst < Duration::from_millis(100), "{channel:?}: {worst:?}");
    }
    blob.await.unwrap();
    assert_eq!(drain.await.unwrap(), 32 << 23);
}

/// Waits until both ends of a link keep `every`.
async fn paced(a: &TcpLink, b: &TcpLink, every: Duration) {
    within("pace", async {
        while a.shared().heartbeat() != every || b.shared().heartbeat() != every {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_pace_holds_on_both_sides_within_bounds() {
    let w = World::new(13).await;
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    let (phone, accepted) = tokio::join!(w.phone_dial(), listener.accept());
    let phone = phone.unwrap();
    let (host, _) = accepted.unwrap();
    let own = quick().heartbeat;
    paced(&phone, &host, own).await;

    // The phone slows the link down: the host follows, and the link lives
    // on well past the pings it no longer sends.
    phone.pace(Some(Duration::from_secs(2)));
    paced(&phone, &host, Duration::from_secs(2)).await;
    tokio::time::sleep(quick().heartbeat_timeout * 3).await;
    assert!(!phone.shared().ended() && !host.shared().ended());

    // Never faster than a side's own, never slower than the longest.
    phone.pace(Some(Duration::from_millis(10)));
    paced(&phone, &host, own).await;
    phone.pace(Some(Duration::from_hours(24)));
    paced(&phone, &host, crate::link::PACE_MAX).await;

    // Back to each its own; the host may pace too.
    host.pace(None);
    paced(&phone, &host, own).await;
}

/// The real LocalAPI client, against a served fake on this platform's
/// kind of endpoint.
#[tokio::test]
async fn the_http_client_reads_a_served_localapi() {
    let net = FakeTailnet::new();
    net.upsert(FakeNode::new("H14", ip(14, 1), 99).tagged(HOST_TAG));
    net.upsert(FakeNode::new("P14", ip(14, 2), 1));
    let dir = tempfile::tempdir().unwrap();
    let endpoint = if cfg!(windows) {
        format!(r"\\.\pipe\collie-test-lapi-{}", std::process::id())
    } else {
        dir.path().join("lapi.sock").to_str().unwrap().to_owned()
    };
    let _server = net.serve("H14", &endpoint).unwrap();
    let mut config = config();
    config.localapi = endpoint;
    let host = Tailnet::start(config, PeerRole::Host, quick())
        .await
        .unwrap();
    assert_eq!(host.me().id.as_str(), "H14");
    let mut roster = host.roster();
    assert!(roster.borrow().peers.keys().any(|id| id.as_str() == "P14"));
    // The bus says when the Tailnet changes.
    net.remove("P14");
    within("bus", roster.wait_for(|r| r.peers.is_empty()))
        .await
        .unwrap();
    // WhoIs over HTTP: a node that is not there is refused.
    let mut listener = host.listen(COLLIE_PORT, &[PeerRole::Client]).await.unwrap();
    let options = DialOptions {
        bind: Some(ip(14, 2)),
        link: quick(),
    };
    assert!(matches!(
        crate::dial(SocketAddr::new(ip(14, 1), COLLIE_PORT), &options).await,
        Err(DialError::Refused(CloseReason::Unauthorized))
    ));
    net.upsert(FakeNode::new("P14", ip(14, 2), 1));
    let (phone, accepted) = tokio::join!(
        crate::dial(SocketAddr::new(ip(14, 1), COLLIE_PORT), &options),
        listener.accept()
    );
    assert_eq!(phone.unwrap().remote().as_str(), "H14");
    assert_eq!(accepted.unwrap().1.id.as_str(), "P14");
}

/// Against this machine's real tailscaled (run on purpose:
/// `cargo test -p net-tailscale real_localapi -- --ignored --nocapture`):
/// `Status` names this node and its peers, `WhoIs` answers for this
/// node's own address and not for an address outside the Tailnet, and
/// the IPN bus delivers its first change at once.
#[tokio::test]
#[ignore = "needs a running tailscaled"]
#[expect(
    clippy::print_stdout,
    reason = "what the real Tailnet looks like is the evidence"
)]
async fn real_localapi() {
    use crate::localapi::http::{HttpApi, default_endpoint};
    use crate::localapi::{Bus as _, LocalApi as _};

    let api = HttpApi::new(default_endpoint());
    let status = within("status", api.status()).await.unwrap();
    assert_eq!(status.backend_state, "Running");
    let me = status.self_.expect("Status has Self");
    let peers = status.peer.unwrap_or_default();
    let my_ip = *me
        .tailscale_ips
        .as_ref()
        .and_then(|ips| ips.iter().find(|ip| ip.is_ipv4()))
        .expect("this node has a Tailscale IPv4 address");
    println!(
        "self {} ({}) at {my_ip}; {} peers",
        me.id,
        me.host_name,
        peers.len()
    );
    for peer in peers.values() {
        let path = if peer.cur_addr.is_empty() {
            format!("relay {:?}", peer.relay)
        } else {
            "direct".to_owned()
        };
        println!(
            "peer {} ({}) tags {:?} shared {} {path}",
            peer.id, peer.host_name, peer.tags, peer.sharee_node
        );
    }

    let mine = within("whois", api.whois(SocketAddr::new(my_ip, 1)))
        .await
        .unwrap()
        .expect("WhoIs knows this node");
    assert_eq!(mine.node.stable_id, me.id);
    let outside = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 1);
    assert!(
        within("whois outside", api.whois(outside))
            .await
            .unwrap()
            .is_none()
    );

    let mut bus = within("watch", api.watch()).await.unwrap();
    within("first change", bus.changed()).await.unwrap();
}

/// The bus cannot be watched: `status` is read all the same, and the
/// roster follows the Tailnet.
#[tokio::test(start_paused = true)]
async fn the_roster_stays_current_while_the_bus_cannot_be_watched() {
    let net = FakeTailnet::new();
    net.upsert(FakeNode::new("H16", ip(16, 1), 99).tagged(HOST_TAG));
    net.refuse_bus(true);
    let host = Tailnet::start_fake(&net, "H16", config(), PeerRole::Host, quick())
        .await
        .unwrap();
    let mut roster = host.roster();
    net.upsert(FakeNode::new("P16", ip(16, 2), 1));
    let started = tokio::time::Instant::now();
    within(
        "the phone in the roster",
        roster.wait_for(|r| r.peers.keys().any(|id| id.as_str() == "P16")),
    )
    .await
    .unwrap();
    assert!(started.elapsed() <= crate::node::POLL * 2);
}

/// This node is renamed and moves to another address: it is said so, and
/// listened for at the new address alone.
#[tokio::test]
async fn this_nodes_name_and_addresses_are_followed_and_listened_on() {
    let mut w = World::new(17).await;
    let mut listener = w
        .host
        .listen(COLLIE_PORT, &[PeerRole::Client])
        .await
        .unwrap();
    assert_eq!(*listener.bound().borrow(), [w.host_addr]);
    let mut me = w.host.me_changes();
    w.net.update("H17", |node| {
        node.host_name = "desk".to_owned();
        node.ips = vec![ip(17, 3)];
    });
    let moved = SocketAddr::new(ip(17, 3), COLLIE_PORT);
    within("the new name", me.wait_for(|me| me.label == "desk"))
        .await
        .unwrap();
    assert_eq!(w.host.me().addrs, [ip(17, 3)]);
    within(
        "the new address bound",
        listener.bound().wait_for(|b| *b == [moved]),
    )
    .await
    .unwrap();

    let old = w.host_addr;
    w.host_addr = moved;
    let (phone, accepted) = tokio::join!(w.phone_dial(), listener.accept());
    phone.unwrap();
    accepted.unwrap();
    assert!(
        TcpStream::connect(old).await.is_err(),
        "the old address is still listened on"
    );
}
