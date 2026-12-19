//! The engine's own bookkeeping, without a network: what a dial loop let
//! go of, or a link gone, says is not taken as of the host now; an image
//! gone for a while is asked again; a deleted session's shells still
//! seen to are asked of again once the link is back.

use std::sync::Mutex;

use core_schema::bulk::{BulkBody, BulkDown, BulkUp, ImageRefused};
use core_schema::control::{
    CleanupPhase, KnownPeer, Notice, PeerRole, PeerWelcome, Refusal, Refused, ShellCleanup,
};
use core_schema::ids::{ImageKey, SessionId, TermId};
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

/// A phone, what it tells, what it sends itself, its store's folder, and
/// what it asked over Bulk of the last link it kept.
struct Rig {
    phone: Phone,
    told: Arc<Mutex<Vec<Update>>>,
    msgs: mpsc::UnboundedReceiver<Msg>,
    dir: tempfile::TempDir,
    bulk: Option<mpsc::UnboundedReceiver<BulkUp>>,
    /// What it sent over Ch0 of the last link it kept.
    control: Option<mpsc::UnboundedReceiver<Control>>,
}

fn rig() -> Rig {
    rig_in(tempfile::tempdir().unwrap())
}

/// A phone started on the stores in `dir`.
fn rig_in(dir: tempfile::TempDir) -> Rig {
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = told.clone();
    let (to_self, msgs) = mpsc::unbounded_channel();
    let phone = State::new(
        Arc::new(Nowhere),
        PhoneHosts::open(&dir.path().join("hosts.db")).unwrap(),
        Mirror::open(&dir.path().join("mirror.db")).unwrap(),
        Box::new(move |update| tell.lock().unwrap().push(update)),
        to_self,
    )
    .unwrap();
    Rig {
        phone,
        told,
        msgs,
        dir,
        bulk: None,
        control: None,
    }
}

/// A link's handles that lead nowhere, but for what it asks over Bulk and
/// sends over Ch0.
fn handles() -> (
    Linked,
    mpsc::UnboundedReceiver<BulkUp>,
    mpsc::UnboundedReceiver<Control>,
) {
    let (bulk, asked) = mpsc::unbounded_channel();
    let (control, sent) = mpsc::unbounded_channel();
    let linked = Linked {
        control,
        live: mpsc::unbounded_channel().0,
        term: mpsc::unbounded_channel().0,
        bulk,
        close: Box::new(|_| {}),
        pace: Box::new(|_| {}),
    };
    (linked, asked, sent)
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
        let (linked, asked, sent) = handles();
        self.phone.handle(Msg::Linked {
            target: Target::Seed("desk".to_owned()),
            lifetime,
            address: "desk".to_owned(),
            host: HOST,
            linked,
            decide,
        });
        let verdict = verdict.blocking_recv_or_now();
        if matches!(verdict, Verdict::Keep(_)) {
            self.bulk = Some(asked);
            self.control = Some(sent);
        }
        verdict
    }

    /// The image asked of the link kept last: its request.
    fn asked_image(&mut self) -> Option<u32> {
        match self.bulk.as_mut()?.try_recv().ok()? {
            BulkUp::TermImage { id, .. } => Some(id),
            other => panic!("asked {other:?}"),
        }
    }

    /// Whether the phone told the view `key` failed.
    fn told_failed(&self, key: ImageKey) -> bool {
        self.told()
            .iter()
            .any(|u| matches!(u, Update::Image { key: k, image: None, .. } if *k == key))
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
            link: Some(handles().0),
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

/// An image the host said is gone is said to have failed once, then asked
/// again once [`images::GONE_FOR`] has passed, and when the link is made
/// again; drawn by then, it is given.
#[tokio::test(start_paused = true)]
async fn an_image_gone_for_a_while_is_asked_again() {
    let mut rig = rig();
    rig.follow(1);
    let Verdict::Keep(conn) = rig.reached(1) else {
        panic!("the link was not kept");
    };
    let (term, key) = (TermId(4), ImageKey([7; 32]));
    let want = Wanted {
        key,
        width: 2,
        height: 1,
    };
    rig.phone.handle(Msg::Images(images::ImageMsg::Want {
        host: HOST,
        term,
        wanted: vec![want],
        long_side: 100,
    }));
    let gone = |rig: &mut Rig, id: u32| {
        rig.phone.handle(Msg::Down {
            host: HOST,
            conn,
            down: Down::Bulk(BulkDown {
                id,
                body: BulkBody::ImageRefused(ImageRefused::Gone),
            }),
        });
    };
    let first = rig.asked_image().expect("the image was not asked for");
    gone(&mut rig, first);
    assert!(rig.told_failed(key));
    // Not asked again meanwhile, however often the view wants it.
    rig.phone.handle(Msg::Images(images::ImageMsg::Want {
        host: HOST,
        term,
        wanted: vec![want],
        long_side: 100,
    }));
    assert_eq!(rig.asked_image(), None);
    assert!(!rig.told_failed(key));

    // Its while over, it is asked again; gone still, it is not said to
    // have failed twice.
    tokio::time::advance(images::GONE_FOR).await;
    let second = loop {
        let msg = tokio::time::timeout(Duration::from_secs(1), rig.msgs.recv())
            .await
            .expect("the image was not asked again")
            .unwrap();
        rig.phone.handle(msg);
        if let Some(id) = rig.asked_image() {
            break id;
        }
    };
    gone(&mut rig, second);
    assert!(!rig.told_failed(key));

    // A link made again asks it at once.
    rig.phone.handle(Msg::Unlinked {
        host: HOST,
        conn,
        why: "gone".to_owned(),
    });
    let Verdict::Keep(_) = rig.reached(1) else {
        panic!("the next link was not kept");
    };
    assert!(rig.asked_image().is_some(), "the image was not asked again");
}

/// A listing told in parts is whole at its last; part 0 begins it again,
/// and one out of turn drops what came until the next part 0.
#[test]
fn a_listing_in_parts_is_whole_at_its_last() {
    let mut told = Paging::default();
    assert_eq!(told.part(0, vec![1, 2], false), None);
    assert_eq!(told.part(1, vec![3], true), Some(vec![1, 2, 3]));
    // A connection lost between parts: the next listing starts afresh.
    assert_eq!(told.part(0, vec![9], false), None);
    assert_eq!(told.part(0, vec![4], true), Some(vec![4]));
    // Out of turn: nothing, until a part 0.
    assert_eq!(told.part(0, vec![5], false), None);
    assert_eq!(told.part(2, vec![6], true), None);
    assert_eq!(told.part(1, vec![7], true), None);
    assert_eq!(told.part(0, Vec::<u8>::new(), true), Some(Vec::new()));
}

impl Rig {
    /// The requests sent over Ch0 of the link kept last.
    fn sent(&mut self) -> Vec<(u32, Request)> {
        let mut sent = Vec::new();
        while let Ok(frame) = self.control.as_mut().unwrap().try_recv() {
            if let Control::Request { id, body } = frame {
                sent.push((id, body));
            }
        }
        sent
    }

    /// The link `conn` brought `control` down.
    fn down(&mut self, conn: u64, control: Control) {
        self.phone.handle(Msg::Down {
            host: HOST,
            conn,
            down: Down::Control(Box::new(control)),
        });
    }

    /// The phone closed and started again on its stores.
    fn restarted(self) -> Self {
        let Self { phone, dir, .. } = self;
        drop(phone);
        rig_in(dir)
    }

    /// The deletes the store keeps.
    fn stored_deletes(&self) -> Vec<(DeviceId, SessionId)> {
        PhoneHosts::open(&self.dir.path().join("hosts.db"))
            .unwrap()
            .deleting()
            .unwrap()
    }

    /// A link to the host, welcomed.
    fn welcomed(&mut self) -> u64 {
        let Verdict::Keep(conn) = self.reached(1) else {
            panic!("the link was not kept");
        };
        self.phone.handle(Msg::Down {
            host: HOST,
            conn,
            down: welcome(&[]),
        });
        conn
    }

    /// What the phone told of shells seen to.
    fn cleanups_told(&self) -> Vec<(SessionId, Result<ShellCleanup, Refusal>)> {
        self.told()
            .into_iter()
            .filter_map(|u| match u {
                Update::ShellCleanup {
                    session, cleanup, ..
                } => Some((session, cleanup)),
                _ => None,
            })
            .collect()
    }
}

fn in_progress() -> ShellCleanup {
    ShellCleanup {
        unseen: Some("the terminals did not answer".to_owned()),
        phase: CleanupPhase::InProgress,
        ..ShellCleanup::default()
    }
}

fn delete(rig: &mut Rig, session: SessionId) -> u32 {
    rig.phone.handle(Msg::Ask {
        host: HOST,
        ticket: 5,
        ask: Ask::Delete {
            session,
            stop_shells: vec!["a".to_owned()],
        },
    });
    let [(id, Request::Delete { .. })] = rig.sent()[..] else {
        panic!("no delete sent");
    };
    id
}

/// A delete whose answer was lost with the link is kept before it is
/// sent, across the app's restart too: once the host welcomes the phone
/// again, how it ended is looked up, the delete never asked again, and
/// what the host says is told; settled, it is let go.
#[tokio::test]
async fn a_delete_whose_answer_was_lost_is_looked_up_never_asked_again() {
    let session = SessionId([9; 16]);
    let mut rig = rig();
    rig.follow(1);
    let first = rig.welcomed();
    rig.sent();
    delete(&mut rig, session);
    assert_eq!(rig.stored_deletes(), [(HOST, session)], "kept before sent");
    // The host deletes it; its answer is lost with the link, and the app
    // is closed meanwhile.
    rig.phone.handle(Msg::Unlinked {
        host: HOST,
        conn: first,
        why: "gone".to_owned(),
    });
    let mut rig = rig.restarted();
    rig.follow(1);
    let Verdict::Keep(second) = rig.reached(1) else {
        panic!("the next link was not kept");
    };
    assert!(rig.sent().is_empty(), "asked before the host welcomed it");
    rig.phone.handle(Msg::Down {
        host: HOST,
        conn: second,
        down: welcome(&[]),
    });
    let [(looked, Request::LookUpShellCleanup { session: asked })] = rig.sent()[..] else {
        panic!("not looked up");
    };
    assert_eq!(asked, session);
    // Still tried by the host: nothing told yet, still kept.
    rig.down(
        second,
        Control::Reply {
            id: looked,
            body: Reply::Deleted(in_progress()),
        },
    );
    assert_eq!(rig.cleanups_told(), []);
    assert_eq!(rig.stored_deletes(), [(HOST, session)]);
    // The host says how it ended.
    rig.down(
        second,
        Control::Notice(Notice::ShellCleanup {
            session,
            cleanup: ShellCleanup::default(),
        }),
    );
    assert_eq!(
        rig.cleanups_told(),
        [(session, Ok(ShellCleanup::default()))]
    );
    assert_eq!(rig.stored_deletes(), [], "settled, it is let go");
    rig.phone.handle(Msg::Unlinked {
        host: HOST,
        conn: second,
        why: "gone".to_owned(),
    });
    rig.welcomed();
    assert_eq!(rig.sent(), [], "looked up once settled");
}

/// Looked up, the host saying it never deleted the session, or knows no
/// deletion of it, is told and the delete let go; a refusal that settles
/// nothing (the host starting) keeps it, looked up with the next link.
#[tokio::test]
async fn a_lookup_the_host_refuses_is_told_or_kept_as_the_refusal_says() {
    let (live, unknown, starting) = (SessionId([1; 16]), SessionId([2; 16]), SessionId([3; 16]));
    let mut rig = rig();
    rig.follow(1);
    let first = rig.welcomed();
    rig.sent();
    for session in [live, unknown, starting] {
        delete(&mut rig, session);
    }
    rig.phone.handle(Msg::Unlinked {
        host: HOST,
        conn: first,
        why: "gone".to_owned(),
    });
    let second = rig.welcomed();
    let refusal = |why, detail: &str| Reply::Refused(Refusal::new(why, detail));
    for (id, request) in rig.sent() {
        let Request::LookUpShellCleanup { session } = request else {
            panic!("asked {request:?}");
        };
        let body = match session {
            s if s == live => refusal(Refused::SessionLive, "not deleted"),
            s if s == unknown => refusal(Refused::NoSuchSession, "no deletion known"),
            _ => refusal(Refused::HostStarting, "retry"),
        };
        rig.down(second, Control::Reply { id, body });
    }
    let told: Vec<_> = rig
        .cleanups_told()
        .into_iter()
        .map(|(session, told)| (session, told.unwrap_err().why))
        .collect();
    assert_eq!(
        told,
        [
            (live, Refused::SessionLive),
            (unknown, Refused::NoSuchSession)
        ]
    );
    assert_eq!(rig.stored_deletes(), [(HOST, starting)]);
}

/// A delete the host refuses deleted nothing: let go. One never sent (no
/// link) is not kept either.
#[tokio::test]
async fn a_delete_refused_or_never_sent_is_not_kept() {
    let session = SessionId([9; 16]);
    let mut rig = rig();
    rig.phone.handle(Msg::Ask {
        host: HOST,
        ticket: 4,
        ask: Ask::Delete {
            session,
            stop_shells: Vec::new(),
        },
    });
    assert_eq!(rig.stored_deletes(), [], "kept though never sent");
    rig.follow(1);
    let conn = rig.welcomed();
    rig.sent();
    let id = delete(&mut rig, session);
    rig.down(
        conn,
        Control::Reply {
            id,
            body: Reply::Refused(Refusal::new(Refused::SessionLive, "it is live")),
        },
    );
    assert_eq!(rig.stored_deletes(), []);
}

/// Given up on by the host, a cleanup stays kept and is told each time it
/// is looked up, until the person's retry settles it.
#[tokio::test]
async fn a_cleanup_given_up_on_is_kept_until_a_retry_settles_it() {
    let session = SessionId([9; 16]);
    let exhausted = ShellCleanup {
        failed: vec![(TermId(3), "it would not exit".to_owned())],
        phase: CleanupPhase::Exhausted,
        ..ShellCleanup::default()
    };
    let mut rig = rig();
    rig.follow(1);
    let conn = rig.welcomed();
    rig.sent();
    let id = delete(&mut rig, session);
    rig.down(
        conn,
        Control::Reply {
            id,
            body: Reply::Deleted(in_progress()),
        },
    );
    rig.down(
        conn,
        Control::Notice(Notice::ShellCleanup {
            session,
            cleanup: exhausted.clone(),
        }),
    );
    assert_eq!(rig.cleanups_told(), [(session, Ok(exhausted.clone()))]);
    assert_eq!(rig.stored_deletes(), [(HOST, session)]);
    rig.phone.handle(Msg::Unlinked {
        host: HOST,
        conn,
        why: "gone".to_owned(),
    });
    let conn = rig.welcomed();
    let [(looked, Request::LookUpShellCleanup { .. })] = rig.sent()[..] else {
        panic!("not looked up");
    };
    rig.down(
        conn,
        Control::Reply {
            id: looked,
            body: Reply::Deleted(exhausted.clone()),
        },
    );
    assert_eq!(
        rig.cleanups_told(),
        [(session, Ok(exhausted))],
        "told again"
    );
    rig.phone.handle(Msg::Ask {
        host: HOST,
        ticket: 6,
        ask: Ask::RetryShellCleanup { session },
    });
    let [(retried, Request::RetryShellCleanup { session: asked })] = rig.sent()[..] else {
        panic!("not retried");
    };
    assert_eq!(asked, session);
    rig.down(
        conn,
        Control::Reply {
            id: retried,
            body: Reply::Deleted(ShellCleanup::default()),
        },
    );
    assert!(
        rig.told()
            .iter()
            .any(|u| matches!(u, Update::Answer { ticket: 6, .. }))
    );
    assert_eq!(rig.stored_deletes(), [], "settled by the retry");
}
