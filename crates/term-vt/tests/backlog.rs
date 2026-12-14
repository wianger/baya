//! Acceptance (P4): however much of the stream a backlog skips, and
//! whenever a receiver starts over, the next frame brings it to exactly the
//! engine's screen, cell by cell.

mod common;

use core_ports::VtEngine as _;
use core_reducer::{TermOutcome, Terminal};
use core_schema::ids::TermId;
use core_schema::term::TermFrame;
use proptest::prelude::*;
use term_vt::GhosttyEngine;

/// A piece of what programs write.
fn fragment() -> impl Strategy<Value = Vec<u8>> {
    let text = prop_oneof![
        "[a-z ]{1,12}".prop_map(String::into_bytes),
        Just("中文".as_bytes().to_vec()),
        Just("👍🏽".as_bytes().to_vec()),
        Just("👨\u{200d}👩\u{200d}👧".as_bytes().to_vec()),
        Just("e\u{301}".as_bytes().to_vec()),
        Just(b"\r\n".to_vec()),
        Just(b"\r".to_vec()),
        Just(b"\n".to_vec()),
        Just(b"\x08".to_vec()),
        Just(b"\t".to_vec()),
    ];
    let csi = |s: String| format!("\x1b[{s}").into_bytes();
    let sgr = prop_oneof![
        prop::sample::select(vec![0u8, 1, 2, 3, 4, 5, 7, 8, 9, 21, 22, 23, 24, 53])
            .prop_map(|n| format!("{n}m")),
        (30u8..=37).prop_map(|n| format!("{n}m")),
        (40u8..=47).prop_map(|n| format!("{n}m")),
        any::<u8>().prop_map(|n| format!("38;5;{n}m")),
        any::<u8>().prop_map(|n| format!("48;5;{n}m")),
        any::<[u8; 3]>().prop_map(|[r, g, b]| format!("38;2;{r};{g};{b}m")),
        any::<[u8; 3]>().prop_map(|[r, g, b]| format!("48;2;{r};{g};{b}m")),
        (1u8..=5).prop_map(|n| format!("4:{n}m")),
    ]
    .prop_map(csi);
    let movement = prop_oneof![
        (1u8..30, 1u8..50).prop_map(|(r, c)| format!("{r};{c}H")),
        (0u8..3).prop_map(|n| format!("{n}J")),
        (0u8..3).prop_map(|n| format!("{n}K")),
        (1u8..20, 1u8..20).prop_map(|(t, b)| format!("{t};{b}r")),
        Just("r".to_owned()),
        (1u8..4).prop_map(|n| format!("{n}L")),
        (1u8..4).prop_map(|n| format!("{n}M")),
        (1u8..4).prop_map(|n| format!("{n}@")),
        (1u8..4).prop_map(|n| format!("{n}P")),
        (1u8..4).prop_map(|n| format!("{n}X")),
        (1u8..4).prop_map(|n| format!("{n}S")),
        (1u8..4).prop_map(|n| format!("{n}T")),
        (0u8..7).prop_map(|n| format!("{n} q")),
        Just("!p".to_owned()),
    ]
    .prop_map(csi);
    let modes = prop::sample::select(vec![
        "\x1b[?1049h",
        "\x1b[?1049l",
        "\x1b[?1h",
        "\x1b[?1l",
        "\x1b[?2004h",
        "\x1b[?2004l",
        "\x1b[?1000h",
        "\x1b[?1006h",
        "\x1b[?1000l",
        "\x1b[>3u",
        "\x1b[<u",
        "\x1b[?25l",
        "\x1b[?25h",
        "\x1b[?2027l",
        "\x1b[?2027h",
        "\x1bc",
        "\x1b7",
        "\x1b8",
    ])
    .prop_map(|s| s.as_bytes().to_vec());
    prop_oneof![
        6 => text,
        3 => sgr,
        3 => movement,
        1 => modes,
        1 => image(),
        1 => prop::collection::vec(any::<u8>(), 1..8),
    ]
}

/// Kitty graphics: images placed at the cursor, over placeholder cells,
/// and deleted.
fn image() -> impl Strategy<Value = Vec<u8>> {
    // An opaque RGB image of `w`×`h`, all one grey, base64.
    let pixels = |w: u8, h: u8| {
        let bytes = usize::from(w) * usize::from(h) * 3;
        "gICA".repeat(bytes / 3)
    };
    let put =
        (1u8..4, 1u8..6, 1u8..6, 0u8..4, 0u8..4, -2i8..2).prop_map(move |(id, w, h, c, r, z)| {
            let size = if c > 0 && r > 0 {
                format!(",c={c},r={r}")
            } else {
                String::new()
            };
            let data = pixels(w, h);
            format!("\x1b_Ga=T,i={id},f=24,s={w},v={h},z={z},q=2{size};{data}\x1b\\")
        });
    let virtual_put = (4u8..6, 1u8..4, 1u8..3).prop_map(move |(id, c, r)| {
        let data = pixels(2, 2);
        format!("\x1b_Ga=T,U=1,i={id},f=24,s=2,v=2,c={c},r={r},q=2;{data}\x1b\\")
    });
    // Placeholder cells of image 4 or 5: row and column diacritics.
    let marks = ['\u{305}', '\u{30D}', '\u{30E}'];
    let cells = (4u8..6, 0usize..2, 0usize..3, 1usize..4).prop_map(move |(id, row, col, n)| {
        let mut text = format!("\x1b[38;5;{id}m");
        for i in 0..n {
            text.push('\u{10EEEE}');
            text.push(marks[row]);
            text.push(marks[(col + i).min(2)]);
        }
        text + "\x1b[39m"
    });
    let delete = prop_oneof![
        Just("\x1b_Ga=d,q=2\x1b\\".to_owned()),
        Just("\x1b_Ga=d,d=A,q=2\x1b\\".to_owned()),
        (1u8..6).prop_map(|id| format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")),
    ];
    prop_oneof![3 => put, 1 => virtual_put, 2 => cells, 1 => delete].prop_map(String::into_bytes)
}

#[derive(Clone, Debug)]
enum Op {
    /// Program output, cut wherever the stream happened to be read.
    Feed(Vec<u8>),
    Resize(u16, u16),
    /// Whether the sender gets to send after this op, or is backlogged.
    Link(bool),
    /// The receiver loses its screen (reconnects) without the sender knowing.
    Restart,
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    let feed = (
        prop::collection::vec(fragment(), 1..6),
        any::<prop::sample::Index>(),
    )
        .prop_map(|(pieces, cut)| {
            let bytes: Vec<u8> = pieces.concat();
            let at = cut.index(bytes.len() + 1);
            vec![
                Op::Feed(bytes[..at].to_vec()),
                Op::Feed(bytes[at..].to_vec()),
            ]
        });
    let op = prop_oneof![
        12 => feed,
        1 => (1u16..40, 1u16..16).prop_map(|(c, r)| vec![Op::Resize(c, r)]),
        6 => any::<bool>().prop_map(|open| vec![Op::Link(open)]),
        1 => Just(vec![Op::Restart]),
    ];
    prop::collection::vec(op, 1..80).prop_map(|v| v.concat())
}

struct Sender {
    /// The frame the receiver was last brought to, as the sender believes.
    sent: Option<u64>,
}

impl Sender {
    fn frame_no(frame: &TermFrame) -> u64 {
        match frame {
            TermFrame::Snapshot(s) => s.frame_no,
            TermFrame::Diff(d) => d.frame_no,
            TermFrame::Lines(l) => l.frame_no,
        }
    }

    /// Brings the receiver to the engine's screen, as collied would: the
    /// next frame since the last one sent, and a snapshot when the
    /// receiver asks for one.
    fn send(&mut self, vt: &mut GhosttyEngine, receiver: &mut Terminal) {
        let frame = match self.sent {
            None => Some(TermFrame::Snapshot(vt.snapshot())),
            Some(sent) => vt.frame_since(sent),
        };
        let Some(frame) = frame else {
            // Nothing new; a receiver that starts over asks for a snapshot.
            if receiver.screen().is_none() {
                self.sent = None;
                self.send(vt, receiver);
            }
            return;
        };
        let frame_no = Self::frame_no(&frame);
        let (next, outcome) = std::mem::take(receiver).apply(frame);
        *receiver = next;
        match outcome {
            TermOutcome::Applied => self.sent = Some(frame_no),
            TermOutcome::NeedSnapshot => {
                self.sent = None;
                self.send(vt, receiver);
            }
            TermOutcome::Rejected(why) => panic!("the engine produced a bad frame: {why}"),
            TermOutcome::Held => panic!("the engine produced a part"),
        }
    }
}

fn check(vt: &mut GhosttyEngine, receiver: &Terminal) {
    let own = Terminal::default()
        .apply(TermFrame::Snapshot(vt.snapshot()))
        .0;
    assert_eq!(
        common::drawn(receiver.screen().expect("a screen")),
        common::drawn(own.screen().unwrap())
    );
}

proptest! {
    // `PROPTEST_CASES` runs more, e.g. before a release.
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(300),
        ..ProptestConfig::default()
    })]

    #[test]
    fn the_receiver_always_catches_up_exactly(
        size in (1u16..40, 1u16..16),
        script in ops(),
    ) {
        let mut vt = GhosttyEngine::new(TermId(3), size.0, size.1, term_vt::Config::new(testkit::TERM_PROFILE));
        let mut receiver = Terminal::default();
        let mut sender = Sender { sent: None };
        let mut open = true;
        for op in script {
            match op {
                Op::Feed(bytes) => vt.feed(&bytes),
                Op::Resize(cols, rows) => vt.resize(cols, rows),
                Op::Link(now) => open = now,
                Op::Restart => receiver = Terminal::default(),
            }
            if open {
                sender.send(&mut vt, &mut receiver);
                check(&mut vt, &receiver);
            }
        }
        sender.send(&mut vt, &mut receiver);
        check(&mut vt, &receiver);
    }
}

#[test]
fn a_flood_of_new_styles_renumbers_the_table_behind_a_cut() {
    let mut vt = GhosttyEngine::new(
        TermId(3),
        80,
        24,
        term_vt::Config::new(testkit::TERM_PROFILE),
    );
    let mut follower = Terminal::default();
    let mut sender = Sender { sent: None };
    sender.send(&mut vt, &mut follower);
    let lagging_at = vt.frame_no();
    // 6000 distinct colors: more than the table keeps before renumbering.
    for i in 0..6000u32 {
        let [_, r, g, b] = i.to_be_bytes();
        vt.feed(format!("\x1b[38;2;{r};{g};{b}mx").as_bytes());
        if i % 7 == 0 {
            sender.send(&mut vt, &mut follower);
            check(&mut vt, &follower);
        }
    }
    sender.send(&mut vt, &mut follower);
    check(&mut vt, &follower);
    // A receiver from before the renumbering gets a snapshot, which names
    // only the styles on screen.
    let Some(TermFrame::Snapshot(snapshot)) = vt.frame_since(lagging_at) else {
        panic!("a cut requires a snapshot");
    };
    let on_screen: std::collections::BTreeSet<_> = snapshot
        .lines
        .iter()
        .flat_map(|l| l.runs.iter().map(|r| r.cell.style))
        .collect();
    assert_eq!(snapshot.styles.len(), on_screen.len());
    assert!(on_screen.len() <= 80 * 24 + 1);
}
