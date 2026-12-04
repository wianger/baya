//! A host on the Tailnet (design §4, §7): a real cockpitd on a fake
//! LocalAPI, phones on real TCP links over loopback. The first start takes
//! the host's ID from the Tailnet and keeps it; every phone hears the
//! host's welcome first, then its path, agents, repositories and sessions;
//! a phone that leaves the Tailnet is cut off at once
//! and its push registration goes; a node with another ID never serves the
//! data of this host.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use core_ports::{Channel, CloseReason, Duplex as _, LinkEnd, PathKind, Transport as _};
use core_schema::codec;
use core_schema::control::{Control, Notice, PeerRole, PushRegistration, Reply, Request};
use core_schema::ids::DeviceId;
use net_tailscale::{COCKPIT_PORT, DialError, DialOptions, LinkConfig, LinkStream, TcpLink};
use store_sqlite::{HostPush, StoreRoot};
use support::{Daemon, FakeNet, Logs, configure};

const QUICK: Duration = Duration::from_secs(5);

/// A phone linked to the host, past its welcome.
struct Phone {
    link: TcpLink,
    ch0: LinkStream,
    /// Notices that arrived while waiting for something else.
    notices: Vec<Notice>,
}

async fn dial(from: IpAddr, host: IpAddr) -> Result<TcpLink, DialError> {
    net_tailscale::dial(
        SocketAddr::new(host, COCKPIT_PORT),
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
        Self {
            link,
            ch0,
            notices: Vec::new(),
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

    async fn register(&mut self, token: &str) {
        let request = Control::Request {
            id: 1,
            body: Request::RegisterPush(PushRegistration {
                token: token.to_owned(),
                push_key: push_seal::public_key(&[5; 32]),
                kid: [1; 8],
            }),
        };
        self.ch0.send(codec::encode(&request)).await.unwrap();
        loop {
            match self.frame().await {
                Control::Reply { id: 1, body } => return assert_eq!(body, Reply::Registered),
                Control::Notice(notice) => self.notices.push(notice),
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}

/// The tokens the host keeps, once they are `expected`.
async fn registered(root: &std::path::Path, expected: &[&str]) {
    let deadline = Instant::now() + QUICK;
    loop {
        let mut left: Vec<String> = HostPush::open(&StoreRoot::new(root))
            .unwrap()
            .registrations()
            .unwrap()
            .into_iter()
            .map(|r| r.token)
            .collect();
        left.sort();
        if left == expected {
            return;
        }
        assert!(Instant::now() < deadline, "registrations: {left:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_host_serves_the_tailnet_and_cuts_off_who_leaves_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("host");
    let _logs = Logs(root.clone());
    let mut net = FakeNet::new(210, dir.path());
    let host = net.host("Hnet", 1);
    net.host("Hother", 2);
    net.relay("Rnet", 3);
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
    assert_eq!(
        daemon.line("online "),
        SocketAddr::new(host.ips[0], COCKPIT_PORT).to_string()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("host")).unwrap().trim(),
        "Hnet"
    );

    // Each phone hears first who the host is and which other hosts and
    // relay the Tailnet has, then how it is reached.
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
        assert_eq!(
            others,
            [
                ("Hother".to_owned(), PeerRole::Host),
                ("Rnet".to_owned(), PeerRole::Relay)
            ]
        );
        // Then how it is reached, what the host can start, where, and the
        // sessions it has: none yet.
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
        assert_eq!(
            phone.frame().await,
            Control::Notice(Notice::Sessions(Vec::new()))
        );
    }
    kept.register("token-kept").await;
    gone.register("token-gone").await;
    registered(&root, &["token-gone", "token-kept"]).await;

    // A phone that leaves the Tailnet is cut off within a second, and its
    // registration goes.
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
    registered(&root, &["token-kept"]).await;
    // The other phone hears of nothing: no host left or came.
    assert!(kept.notices.is_empty(), "{:?}", kept.notices);

    // A device outside the Tailnet's Cockpit roles is refused.
    let refused = dial(gone_node.ips[0], host.ips[0]).await;
    assert!(
        matches!(refused, Err(DialError::Refused(CloseReason::Unauthorized))),
        "{refused:?}"
    );

    // The host comes back as itself.
    daemon.process.kill();
    drop(daemon);
    let daemon = Daemon::start(&root);
    assert_eq!(daemon.line("host "), "Hnet");
    daemon.line("online ");
    let mut again = Phone::connect(kept_node.ips[0], host.ips[0]).await;
    assert!(matches!(
        again.frame().await,
        Control::Notice(Notice::Welcome(_))
    ));
    registered(&root, &["token-kept"]).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn another_node_never_serves_this_hosts_data() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("host");
    let _logs = Logs(root.clone());
    let mut net = FakeNet::new(211, dir.path());
    net.host("Hnew", 1);
    configure(&root, &net.serve("Hnew"));
    std::fs::write(root.join("host"), "Hold\n").unwrap();

    // The data belong to Hold: the daemon runs for them, off the network.
    let daemon = Daemon::start(&root);
    assert_eq!(daemon.line("host "), "Hold");
    let warning = daemon.line("warning off the network: ");
    assert!(
        warning.contains("Hnew") && warning.contains("Hold"),
        "{warning}"
    );
}
