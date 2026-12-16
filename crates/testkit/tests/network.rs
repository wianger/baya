//! A host on the Tailnet (design §4, §7): a real collied on a fake
//! LocalAPI, phones on real TCP links over loopback. The first start takes
//! the host's ID from the Tailnet and keeps it; every phone hears the
//! host's welcome first, then its path, agents, repositories and sessions;
//! a phone that leaves the Tailnet is cut off at once; a host renamed and
//! moved is heard by its phones under its new name and found at its new
//! address; a node with another ID never serves the data of this host.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use collie_config::status::{Network, Status};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use core_ports::{Channel, CloseReason, Duplex as _, LinkEnd, PathKind, Transport as _};
use core_schema::codec;
use core_schema::control::{Control, Notice, PeerRole};
use core_schema::ids::DeviceId;
use net_tailscale::{COLLIE_PORT, DialError, DialOptions, LinkConfig, LinkStream, TcpLink};
use support::{Daemon, FakeNet, Logs, configure};

const QUICK: Duration = Duration::from_secs(5);

/// A phone linked to the host.
struct Phone {
    link: TcpLink,
    ch0: LinkStream,
}

async fn dial(from: IpAddr, host: IpAddr) -> Result<TcpLink, DialError> {
    net_tailscale::dial(
        SocketAddr::new(host, COLLIE_PORT),
        &DialOptions {
            bind: Some(from),
            link: LinkConfig::default(),
        },
    )
    .await
}

impl Phone {
    async fn connect(from: IpAddr, host: IpAddr) -> Self {
        let link = dial(from, host).await.unwrap();
        let ch0 = link.take(Channel::Control).unwrap();
        Self { link, ch0 }
    }

    async fn frame(&mut self) -> Control {
        let frame = tokio::time::timeout(QUICK, self.ch0.recv())
            .await
            .expect("the host went quiet")
            .unwrap()
            .expect("the host closed Ch0");
        codec::decode(&frame).unwrap()
    }

    /// Nothing comes for a while.
    async fn quiet(&mut self) {
        let next = tokio::time::timeout(Duration::from_millis(300), self.ch0.recv()).await;
        assert!(next.is_err(), "{next:?}");
    }
}

/// What collie doctor reads: this collied, with the `echo` agent, on the
/// Tailnet as `name` at `at`.
fn says_it_joined(root: &std::path::Path, name: &str, at: String) {
    let status = Status::read(&root.join("run")).unwrap().unwrap();
    assert_eq!(
        (status.version.as_str(), status.agents, status.network),
        (
            env!("CARGO_PKG_VERSION"),
            vec!["echo".to_owned()],
            Network::Joined {
                name: name.to_owned(),
                addrs: vec![at],
            }
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_host_serves_the_tailnet_and_cuts_off_who_leaves_it() {
    let dir = support::scratch();
    let root = dir.path().join("host");
    let _logs = Logs(root.clone());
    let mut net = FakeNet::new(210, dir.path());
    let host = net.host("Hnet", 1);
    net.host("Hother", 2);
    // Tagged, but not as a host: no Collie role.
    net.net.upsert(
        net_tailscale::fake::FakeNode::new("Sother", net.ip(3), support::TAG_OWNER)
            .tagged("tag:server"),
    );
    let kept_node = net.phone("Pkept", 4);
    let gone_node = net.phone("Pgone", 5);
    configure(&root, &net.serve("Hnet"));
    let repo = dir.path().join("repo");
    configure(
        &root,
        &format!(
            "[agents.echo]\ncommand = [\"echo\"]\n[repos]\nmain = {:?}\n",
            repo.to_str().unwrap()
        ),
    );

    // The first start waits for the Tailnet, which names the host.
    let mut daemon = Daemon::start(&root);
    assert_eq!(daemon.line("host "), "Hnet");
    let at = SocketAddr::new(host.ips[0], COLLIE_PORT).to_string();
    assert_eq!(daemon.line("online "), at);
    says_it_joined(&root, "hnet", at);
    assert_eq!(
        std::fs::read_to_string(root.join("host")).unwrap().trim(),
        "Hnet"
    );

    // Each phone hears first who the host is and which other hosts the
    // Tailnet has, then how it is reached.
    let mut kept = Phone::connect(kept_node.ips[0], host.ips[0]).await;
    let mut gone = Phone::connect(gone_node.ips[0], host.ips[0]).await;
    assert_eq!(kept.link.remote(), DeviceId::from_static("Hnet"));
    for phone in [&mut kept, &mut gone] {
        let Control::Notice(Notice::Welcome(welcome)) = phone.frame().await else {
            panic!("the first frame is no welcome");
        };
        assert_eq!(welcome.device_id, DeviceId::from_static("Hnet"));
        // The host names itself as the Tailnet does.
        assert_eq!(welcome.label, "hnet");
        let others: Vec<(String, PeerRole)> = welcome
            .hosts
            .iter()
            .map(|p| (p.id.to_string(), p.role))
            .collect();
        assert_eq!(others, [("Hother".to_owned(), PeerRole::Host)]);
        // Then how it is reached, what the host can start, where, and the
        // sessions and approvals it has: none yet.
        assert_eq!(
            phone.frame().await,
            Control::Notice(Notice::Path(PathKind::Direct))
        );
        assert_eq!(
            phone.frame().await,
            Control::Notice(Notice::Agents(vec!["echo".to_owned()]))
        );
        assert_eq!(
            phone.frame().await,
            Control::Notice(Notice::Repos(vec!["main".to_owned()]))
        );
        let Control::Notice(sessions) = phone.frame().await else {
            panic!("no listing of the sessions");
        };
        assert_eq!(support::phone::listed_sessions(&sessions), Some(Vec::new()));
        let Control::Notice(runs) = phone.frame().await else {
            panic!("no listing of the runs");
        };
        assert_eq!(support::phone::listed_runs(&runs), Some(Vec::new()));
        assert_eq!(
            phone.frame().await,
            Control::Notice(Notice::Approvals(Vec::new()))
        );
    }
    // A phone that leaves the Tailnet is cut off within a second.
    let left = Instant::now();
    net.net.remove("Pgone");
    let ended = tokio::time::timeout(QUICK, gone.link.ended())
        .await
        .unwrap();
    assert_eq!(ended, LinkEnd::ClosedByPeer(CloseReason::Removed));
    assert!(
        left.elapsed() < Duration::from_secs(1),
        "{:?}",
        left.elapsed()
    );
    // The other phone hears of nothing: no host left or came.
    kept.quiet().await;

    // A device outside the Tailnet's Collie roles is refused.
    let refused = dial(gone_node.ips[0], host.ips[0]).await;
    assert!(
        matches!(refused, Err(DialError::Refused(CloseReason::Unauthorized))),
        "{refused:?}"
    );

    let moved = renamed_and_moved(&net, &daemon, &root, (&mut kept, kept_node.ips[0])).await;

    // The host comes back as itself.
    daemon.process.kill();
    drop(daemon);
    let daemon = Daemon::start(&root);
    assert_eq!(daemon.line("host "), "Hnet");
    daemon.line("online ");
    let mut again = Phone::connect(kept_node.ips[0], moved).await;
    assert!(matches!(
        again.frame().await,
        Control::Notice(Notice::Welcome(_))
    ));
}

/// Renamed and moved to another address: the phone linked hears the new
/// name, and the host is found at the new address, which it returns.
async fn renamed_and_moved(
    net: &FakeNet,
    daemon: &Daemon,
    root: &std::path::Path,
    (kept, from): (&mut Phone, IpAddr),
) -> IpAddr {
    let moved = net.ip(6);
    net.net.update("Hnet", |node| {
        "hdesk".clone_into(&mut node.host_name);
        node.ips = vec![moved];
    });
    let Control::Notice(Notice::Welcome(welcome)) = kept.frame().await else {
        panic!("no welcome under the new name");
    };
    assert_eq!(welcome.label, "hdesk");
    let at = SocketAddr::new(moved, COLLIE_PORT).to_string();
    daemon.expect(&format!("online {at}"));
    says_it_joined(root, "hdesk", at);
    let mut found = Phone::connect(from, moved).await;
    assert!(matches!(
        found.frame().await,
        Control::Notice(Notice::Welcome(_))
    ));
    moved
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn another_node_never_serves_this_hosts_data() {
    let dir = support::scratch();
    let root = dir.path().join("host");
    let _logs = Logs(root.clone());
    let mut net = FakeNet::new(211, dir.path());
    net.host("Hnew", 1);
    configure(&root, &net.serve("Hnew"));
    std::fs::write(root.join("host"), "Hold\n").unwrap();

    // The data belong to Hold: the daemon runs for them, off the network.
    let daemon = Daemon::start(&root);
    assert_eq!(daemon.line("host "), "Hold");
    let why = daemon.line("offline ");
    assert!(
        why.contains("Hnew")
            && why.contains("Hold")
            && why.contains("move the data directory aside"),
        "{why}"
    );
    assert_eq!(
        Status::read(&root.join("run")).unwrap().unwrap().network,
        Network::Offline { why }
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_port_taken_at_start_is_listened_on_once_it_is_free() {
    let dir = support::scratch();
    let root = dir.path().join("host");
    let _logs = Logs(root.clone());
    let mut net = FakeNet::new(212, dir.path());
    let host = net.host("Hbusy", 1);
    configure(&root, &net.serve("Hbusy"));
    // Another program holds the port as the host starts.
    let holder = std::net::TcpListener::bind(SocketAddr::new(host.ips[0], COLLIE_PORT)).unwrap();

    let daemon = Daemon::start(&root);
    assert_eq!(daemon.line("host "), "Hbusy");
    assert_eq!(daemon.line("port-taken "), COLLIE_PORT.to_string());
    // The status says so, for collie doctor to explain.
    assert_eq!(
        Status::read(&root.join("run")).unwrap().unwrap().network,
        Network::PortTaken { port: COLLIE_PORT }
    );
    // Once it lets go, the host comes onto the network by itself.
    drop(holder);
    daemon.line("online ");
    let network = Status::read(&root.join("run")).unwrap().unwrap().network;
    assert!(matches!(network, Network::Joined { .. }), "{network:?}");
}
