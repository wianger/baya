//! The engine's own bookkeeping of links, without a network: what a dial
//! loop let go of, or a link gone, says is not taken as of the host now.

use std::sync::Mutex;

use core_schema::control::{KnownPeer, Notice, PeerRole, PeerWelcome};
use store_sqlite::{Mirror, PhoneHosts};

use super::*;

type Phone = State<Nowhere>;

/// Dials, and is never answered: nothing here leaves the test.
struct Nowhere;

impl Dialer for Nowhere {
    type Link = testkit::MemTransport;

    async fn dial(&self, _: &str) -> Result<Self::Link, DialFailure> {
        std::future::pending().await
    }
}

const HOST: DeviceId = DeviceId::from_static("desk");
const PHONE: DeviceId = DeviceId::from_static("phone");

/// A phone, what it tells, and its store's folder.
struct Rig {
    phone: Phone,
    told: Arc<Mutex<Vec<Update>>>,
    dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = told.clone();
    let phone = State::new(
        Arc::new(Nowhere),
        PhoneHosts::open(&dir.path().join("hosts.db")).unwrap(),
        Mirror::open(&dir.path().join("mirror.db")).unwrap(),
        Box::new(move |update| tell.lock().unwrap().push(update)),
        mpsc::unbounded_channel().0,
    )
    .unwrap();
    Rig { phone, told, dir }
}

/// A link's handles that lead nowhere.
fn handles() -> Linked {
    Linked {
        control: mpsc::unbounded_channel().0,
        live: mpsc::unbounded_channel().0,
        term: mpsc::unbounded_channel().0,
        bulk: mpsc::unbounded_channel().0,
        close: Box::new(|_| {}),
        pace: Box::new(|_| {}),
    }
}

/// A host's welcome naming `others`.
fn welcome(others: &[&'static str]) -> Down {
    Down::Control(Box::new(Control::Notice(Notice::Welcome(PeerWelcome {
        device_id: HOST,
        label: "desk".to_owned(),
        you: PHONE,
        hosts: others
            .iter()
            .map(|name| KnownPeer {
                id: DeviceId::from_static(name),
                label: (*name).to_owned(),
                addrs: vec![(*name).to_owned()],
                role: PeerRole::Host,
            })
            .collect(),
        desktop: false,
    }))))
}

impl Rig {
    /// Follows `desk`, an address the user added, as dial loop
    /// `lifetime`, which never dials.
    fn follow(&mut self, lifetime: u64) {
        self.phone.seeds.insert("desk".to_owned());
        let task = tokio::spawn(std::future::pending::<()>());
        self.phone.targets.insert(
            Target::Seed("desk".to_owned()),
            Follow {
                task: task.abort_handle(),
                lifetime,
                addresses: watch::channel(vec!["desk".to_owned()]).0,
            },
        );
    }

    /// Loop `lifetime` reached [`HOST`]: the engine's word on it.
    fn reached(&mut self, lifetime: u64) -> Verdict {
        let (decide, verdict) = oneshot::channel();
        self.phone.handle(Msg::Linked {
            target: Target::Seed("desk".to_owned()),
            lifetime,
            address: "desk".to_owned(),
            host: HOST,
            linked: handles(),
            decide,
        });
        verdict.blocking_recv_or_now()
    }

    fn told(&self) -> Vec<Update> {
        std::mem::take(&mut *self.told.lock().unwrap())
    }

    fn stored_hosts(&self) -> Vec<DeviceId> {
        PhoneHosts::open(&self.dir.path().join("hosts.db"))
            .unwrap()
            .hosts()
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect()
    }
}

/// The engine answers before it returns: the verdict is there now.
trait Now {
    fn blocking_recv_or_now(self) -> Verdict;
}

impl Now for oneshot::Receiver<Verdict> {
    fn blocking_recv_or_now(mut self) -> Verdict {
        self.try_recv()
            .expect("the engine gave no word on the link")
    }
}

#[tokio::test]
async fn a_dial_loop_let_go_of_is_not_taken_for_the_next() {
    let mut rig = rig();
    rig.follow(2);
    // Loop 1 was let go of; it reached the host, and failed, late.
    assert!(matches!(rig.reached(1), Verdict::Drop));
    rig.phone.handle(Msg::DialFailed {
        target: Target::Seed("desk".to_owned()),
        lifetime: 1,
        failure: DialFailure::Failed("late".to_owned()),
    });
    assert!(rig.phone.failures.is_empty());
    assert!(rig.phone.link(HOST).is_none());

    assert!(matches!(rig.reached(2), Verdict::Keep(_)));
    assert!(rig.phone.link(HOST).is_some());
}

#[tokio::test]
async fn what_a_link_gone_says_is_not_taken_as_the_next_ones() {
    let mut rig = rig();
    rig.follow(1);
    let Verdict::Keep(old) = rig.reached(1) else {
        panic!("the link was not kept");
    };
    rig.phone.handle(Msg::Unlinked {
        host: HOST,
        conn: old,
        why: "gone".to_owned(),
    });
    let Verdict::Keep(new) = rig.reached(1) else {
        panic!("the next link was not kept");
    };
    assert_ne!(old, new);

    // The old link's last words, late: its end, its round trip, and a
    // welcome naming another host.
    rig.phone.handle(Msg::Unlinked {
        host: HOST,
        conn: old,
        why: "late".to_owned(),
    });
    rig.phone.handle(Msg::Rtt {
        host: HOST,
        conn: old,
        rtt: Duration::from_millis(5),
    });
    rig.phone.handle(Msg::Down {
        host: HOST,
        conn: old,
        down: welcome(&["lab"]),
    });
    assert!(rig.phone.link(HOST).is_some(), "the new link was ended");
    assert_eq!(rig.phone.hosts[&HOST].rtt, None);
    assert!(rig.phone.known.is_empty(), "the old link's word was taken");

    // The new link's are.
    rig.phone.handle(Msg::Down {
        host: HOST,
        conn: new,
        down: welcome(&["lab"]),
    });
    assert!(rig.phone.known.contains_key(&DeviceId::from_static("lab")));
}

#[tokio::test]
async fn a_welcome_after_the_host_is_forgotten_writes_nothing_back() {
    let mut rig = rig();
    rig.follow(1);
    let Verdict::Keep(conn) = rig.reached(1) else {
        panic!("the link was not kept");
    };
    rig.phone.handle(Msg::Down {
        host: HOST,
        conn,
        down: welcome(&["lab"]),
    });
    assert!(rig.stored_hosts().contains(&DeviceId::from_static("lab")));
    rig.told();

    rig.phone.handle(Msg::ForgetHost {
        host: HOST,
        ticket: 9,
    });
    let told = rig.told();
    let forgotten = told
        .iter()
        .filter(|u| matches!(u, Update::HostForgotten { host } if *host == HOST))
        .count();
    assert_eq!(forgotten, 1, "{told:?}");
    assert!(told.contains(&Update::Edited {
        ticket: 9,
        error: None
    }));

    // Its link's welcome, read before it closed, comes after.
    rig.phone.handle(Msg::Down {
        host: HOST,
        conn,
        down: welcome(&["lab", "old"]),
    });
    assert!(!rig.phone.hosts.contains_key(&HOST));
    assert!(!rig.phone.known.contains_key(&DeviceId::from_static("old")));
    assert!(
        !rig.stored_hosts().contains(&DeviceId::from_static("old")),
        "a forgotten host's word was stored"
    );
}

#[tokio::test]
async fn a_host_kept_while_another_is_linked_is_said_so_and_left_as_it_was() {
    let mut rig = rig();
    rig.follow(1);
    assert!(matches!(rig.reached(1), Verdict::Keep(_)));
    let lab = DeviceId::from_static("lab");
    rig.phone.hosts.insert(
        lab,
        Host {
            link: Some(handles()),
            ..Host::default()
        },
    );
    rig.told();

    rig.phone.handle(Msg::ForgetHost {
        host: HOST,
        ticket: 3,
    });
    let told = rig.told();
    assert!(
        matches!(
            &told[..],
            [Update::Edited {
                ticket: 3,
                error: Some(_)
            }]
        ),
        "{told:?}"
    );
    assert!(rig.phone.link(HOST).is_some());
}
