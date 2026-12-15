//! The phone's side of Ch2 without a network: what it sends is read from
//! the link's queues, what the host says is handed in.

use std::sync::Mutex;

use core_ports::VtEngine as _;
use core_schema::bulk::{BulkBody, BulkDown, BulkUp};
use core_schema::ids::StyleId;
use core_schema::term::{Cell, CellWidth, Color, History, Row, Run, Style, StyleEntry, Underline};
use store_sqlite::{Mirror, PhoneHosts};
use tokio::sync::mpsc;

use super::super::Host;
use super::super::link::Linked;
use super::*;

type Phone = State<crate::core::Tailnet>;

const TERM: TermId = TermId(5);
const HOST: DeviceId = DeviceId::from_static("host");

/// A phone linked to [`HOST`], what it sends there and what it tells.
struct Rig {
    phone: Phone,
    term: mpsc::UnboundedReceiver<TermUp>,
    bulk: mpsc::UnboundedReceiver<BulkUp>,
    told: Arc<Mutex<Vec<Update>>>,
    _dir: tempfile::TempDir,
}

fn linked() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let told = Arc::new(Mutex::new(Vec::new()));
    let tell = told.clone();
    let mut phone = State::new(
        Arc::new(crate::core::Tailnet),
        PhoneHosts::open(&dir.path().join("hosts.db")).unwrap(),
        Mirror::open(&dir.path().join("mirror.db")).unwrap(),
        Box::new(move |update| tell.lock().unwrap().push(update)),
        mpsc::unbounded_channel().0,
    )
    .unwrap();
    let (term, term_rx) = mpsc::unbounded_channel();
    let (bulk, bulk_rx) = mpsc::unbounded_channel();
    phone.hosts.insert(
        HOST,
        Host {
            link: Some(Linked {
                control: mpsc::unbounded_channel().0,
                live: mpsc::unbounded_channel().0,
                term,
                bulk,
                close: Box::new(|_| {}),
                pace: Box::new(|_| {}),
            }),
            ..Host::default()
        },
    );
    Rig {
        phone,
        term: term_rx,
        bulk: bulk_rx,
        told,
        _dir: dir,
    }
}

impl Rig {
    /// Opens a view of [`TERM`]: the watch it asked for.
    fn open(&mut self, view: u64) -> u64 {
        self.phone.term(TermMsg::Attach {
            host: HOST,
            term: TERM,
            view,
        });
        let sent = self.sent();
        let Some(TermUp::Attach { watch, .. }) = sent.last() else {
            panic!("no attach in {sent:?}");
        };
        *watch
    }

    fn sent(&mut self) -> Vec<TermUp> {
        std::iter::from_fn(|| self.term.try_recv().ok()).collect()
    }

    fn told(&self) -> Vec<Update> {
        std::mem::take(&mut *self.told.lock().unwrap())
    }

    fn frame(&mut self, watch: u64, text: &[u8]) {
        let mut vt = testkit::FakeVtEngine::new(TERM, 4, 1);
        vt.feed(text);
        let frame = TermFrame::Snapshot(vt.snapshot());
        self.phone.term_down(HOST, TermDown::Frame { watch, frame });
    }

    fn typed(&mut self, view: u64, bytes: &[u8]) {
        self.phone.term(TermMsg::Input {
            host: HOST,
            term: TERM,
            view,
            bytes: bytes.to_vec(),
        });
    }

    fn follow(&mut self, generation: u64) {
        self.phone
            .terms
            .attached
            .get_mut(&(HOST, TERM))
            .unwrap()
            .backlog
            .follow(history(generation), 4);
    }

    fn look(&mut self) {
        self.phone.term(TermMsg::Look {
            host: HOST,
            term: TERM,
            from: RowId(0),
            to: RowId(30),
        });
    }

    fn asked(&mut self) -> Vec<BulkUp> {
        std::iter::from_fn(|| self.bulk.try_recv().ok()).collect()
    }
}

fn history(generation: u64) -> History {
    History {
        generation,
        first: RowId(0),
        top: RowId(30),
        image_rev: 0,
    }
}

/// One row of history, the first.
fn one_row() -> TermRows {
    TermRows {
        generation: 1,
        from: RowId(0),
        rows: vec![Row {
            runs: vec![Run {
                cell: Cell {
                    grapheme: "x".to_owned(),
                    width: CellWidth::Narrow,
                    style: StyleId(0),
                },
                count: 4,
            }],
            wrapped: false,
            links: Vec::new(),
        }],
        styles: vec![StyleEntry {
            id: StyleId(0),
            style: Style {
                fg: Color::Default,
                bg: Color::Default,
                underline_color: Color::Default,
                underline: Underline::None,
                attrs: 0,
            },
        }],
        images: Vec::new(),
        image_rev: 0,
    }
}

#[tokio::test]
async fn the_end_of_a_watch_replaced_leaves_the_new_one() {
    let mut l = linked();
    let first = l.open(1);
    l.phone.term(TermMsg::Detach {
        host: HOST,
        term: TERM,
        view: 1,
    });
    let second = l.open(2);
    assert_ne!(first, second);
    // The first watch's failure comes after the second was asked for.
    l.phone.term_down(
        HOST,
        TermDown::Detached {
            term: TERM,
            watch: first,
            why: "it cannot be attached".to_owned(),
        },
    );
    l.frame(second, b"new");
    assert!(l.phone.terms.attached.contains_key(&(HOST, TERM)));
    assert!(
        !l.told()
            .iter()
            .any(|u| matches!(u, Update::Detached { .. }))
    );
}

#[tokio::test]
async fn a_view_replaced_detaches_nothing_when_it_closes() {
    let mut l = linked();
    l.open(1);
    let second = l.open(2);
    l.phone.term(TermMsg::Detach {
        host: HOST,
        term: TERM,
        view: 1,
    });
    assert_eq!(l.sent(), []);
    assert_eq!(l.phone.terms.attached[&(HOST, TERM)].watch, second);
}

#[tokio::test]
async fn frames_of_a_watch_replaced_are_dropped() {
    let mut l = linked();
    let first = l.open(1);
    let second = l.open(2);
    l.frame(first, b"old");
    assert!(
        l.phone.terms.attached[&(HOST, TERM)]
            .screen
            .screen()
            .is_none()
    );
    l.frame(second, b"new");
    assert!(
        l.phone.terms.attached[&(HOST, TERM)]
            .screen
            .screen()
            .is_some()
    );
}

#[tokio::test]
async fn the_last_frame_is_shown_before_the_end() {
    let mut l = linked();
    let watch = l.open(1);
    l.frame(watch, b"done");
    l.told();
    l.phone.term_down(
        HOST,
        TermDown::Detached {
            term: TERM,
            watch,
            why: "the terminal ended".to_owned(),
        },
    );
    let told: Vec<&str> = l
        .told()
        .iter()
        .filter_map(|u| match u {
            Update::Screen { .. } => Some("screen"),
            Update::Detached { .. } => Some("ended"),
            _ => None,
        })
        .collect();
    assert_eq!(told, ["screen", "ended"]);
}

#[tokio::test]
async fn nothing_is_typed_before_the_snapshot_and_it_is_said_so() {
    let mut l = linked();
    let watch = l.open(1);
    l.typed(1, b"ls");
    assert_eq!(l.sent(), []);
    assert!(matches!(l.told()[..], [Update::Unsent { .. }]));
    l.frame(watch, b"$");
    assert!(
        l.told()
            .iter()
            .any(|u| matches!(u, Update::TermLive { live: true, .. }))
    );
    l.typed(1, b"ls");
    assert_eq!(
        l.sent(),
        [TermUp::Input {
            term: TERM,
            watch,
            bytes: b"ls".to_vec()
        }]
    );
}

#[tokio::test]
async fn typing_waits_for_the_screen_after_the_link_comes_back() {
    let mut l = linked();
    let watch = l.open(1);
    l.frame(watch, b"$");
    l.phone.terms_unlinked(HOST);
    assert!(
        l.told()
            .iter()
            .any(|u| matches!(u, Update::TermLive { live: false, .. }))
    );
    l.typed(1, b"rm");
    assert!(matches!(l.told()[..], [Update::Unsent { .. }]));
    l.phone.terms_relinked(HOST);
    let Some(TermUp::Attach { watch: again, .. }) = l.sent().pop() else {
        panic!("not attached again");
    };
    assert_ne!(again, watch);
    // A frame of the watch from before the link went counts for nothing.
    l.frame(watch, b"$");
    l.typed(1, b"rm");
    assert_eq!(l.sent(), []);
    l.frame(again, b"$");
    l.typed(1, b"rm");
    assert_eq!(l.sent().len(), 1);
}

#[tokio::test]
async fn a_view_replaced_types_nothing() {
    let mut l = linked();
    l.open(1);
    let watch = l.open(2);
    l.frame(watch, b"$");
    l.typed(1, b"x");
    assert_eq!(l.sent(), []);
}

#[tokio::test]
async fn an_old_generations_refusal_leaves_the_new_asks_alone() {
    let mut l = linked();
    let watch = l.open(1);
    l.frame(watch, b"$");
    l.follow(1);
    l.look();
    let Some(BulkUp::Rows {
        id, generation: 1, ..
    }) = l.asked().pop()
    else {
        panic!("no rows asked");
    };
    l.follow(2);
    l.look();
    assert!(matches!(
        l.asked()[..],
        [BulkUp::Rows {
            generation: 2,
            from: RowId(0),
            ..
        }]
    ));
    let body = BulkBody::RowsRefused(RowsRefused::Stale(history(2)));
    l.phone.bulk(HOST, BulkDown { id, body });
    // Still asked, so not asked twice; not failed, so the answer is taken.
    l.look();
    assert_eq!(l.asked(), []);
}

#[tokio::test]
async fn a_short_page_is_followed_up_without_another_look() {
    let mut l = linked();
    let watch = l.open(1);
    l.frame(watch, b"$");
    l.follow(1);
    l.look();
    let Some(BulkUp::Rows { id, count, .. }) = l.asked().pop() else {
        panic!("no rows asked");
    };
    assert!(count > 1);
    let body = BulkBody::Rows(one_row());
    l.phone.bulk(HOST, BulkDown { id, body });
    assert!(matches!(
        l.asked()[..],
        [BulkUp::Rows { from: RowId(1), .. }]
    ));
}

#[tokio::test]
async fn input_the_host_did_not_take_is_said_so_for_the_current_watch_alone() {
    let mut l = linked();
    let old = l.open(1);
    let watch = l.open(2);
    l.told();
    l.phone.term_down(
        HOST,
        TermDown::Unsent {
            term: TERM,
            watch: old,
        },
    );
    assert_eq!(l.told(), []);
    l.phone
        .term_down(HOST, TermDown::Unsent { term: TERM, watch });
    assert!(matches!(l.told()[..], [Update::Unsent { .. }]));
}

#[tokio::test]
async fn the_list_is_followed_while_any_screen_follows_it() {
    let mut l = linked();
    l.phone.term(TermMsg::List { host: HOST });
    l.phone.term(TermMsg::List { host: HOST });
    assert_eq!(l.sent(), [TermUp::List], "asked once");
    l.phone.term(TermMsg::Unlist { host: HOST });
    assert_eq!(l.sent(), [], "another still follows it");
    // The link back: still followed.
    l.phone.terms_relinked(HOST);
    assert_eq!(l.sent(), [TermUp::List]);
    l.phone.term(TermMsg::Unlist { host: HOST });
    assert_eq!(l.sent(), [TermUp::Unlist]);
    // One too many: nothing to undo.
    l.phone.term(TermMsg::Unlist { host: HOST });
    assert_eq!(l.sent(), []);
    l.phone.terms_relinked(HOST);
    assert_eq!(l.sent(), []);
}
