//! Golden vectors: for each script, the exact frames a sender produces
//! (postcard bytes, as they go on the wire) and the screen a receiver
//! draws from them. `COLLIE_BLESS=1 cargo test -p term-vt --test golden`
//! rewrites `tests/golden/` after a deliberate change; review the diff.

mod common;

use std::fmt::Write as _;
use std::path::PathBuf;

use core_ports::VtEngine as _;
use core_reducer::Terminal;
use core_schema::ids::TermId;
use core_schema::term::TermFrame;
use term_vt::GhosttyEngine;

enum Step {
    Feed(&'static [u8]),
    Resize(u16, u16),
}
use Step::{Feed, Resize};

fn cases() -> Vec<(&'static str, (u16, u16), Vec<Step>)> {
    let mut cases = vec![
        (
            "plain_text",
            (12, 3),
            vec![Feed(b"hello\r\nworld"), Feed(b"!"), Feed(b"\r\n\r\nscrolls")],
        ),
        (
            "sgr_styles",
            (16, 4),
            vec![
                Feed(b"\x1b[1mbold\x1b[0m \x1b[3;4mit-ul\x1b[0m"),
                Feed(b"\r\n\x1b[4:3;58;2;255;0;0mcurly\x1b[0m \x1b[9;53mso\x1b[0m"),
                Feed(b"\r\n\x1b[31;42mansi\x1b[38;5;208;48;5;17m256\x1b[38;2;1;2;3mrgb\x1b[0m"),
                // Erased cells keep only their background.
                Feed(b"\r\n\x1b[44m\x1b[K\x1b[0mx\x1b[2;7;5;8mdim\x1b[0m"),
            ],
        ),
        (
            "wide_and_graphemes",
            (8, 4),
            vec![
                Feed("中文ab".as_bytes()),
                // Skin tone, ZWJ family, combining accent.
                Feed("\r\n👍🏽👨\u{200d}👩\u{200d}👧e\u{301}".as_bytes()),
                // A wide character that does not fit wraps whole.
                Feed("\r\nabcdefg中".as_bytes()),
            ],
        ),
        (
            // herdr's terminals cluster graphemes, also after a full reset;
            // only the program turns that off.
            "grapheme_modes",
            (12, 4),
            vec![
                Feed("👨\u{200d}👩\u{200d}👧|\r\n".as_bytes()),
                // A reset split across two feeds.
                Feed(b"\x1b"),
                Feed("c👨\u{200d}👩\u{200d}👧|".as_bytes()),
                Feed("\x1b[?2027l\r\n👨\u{200d}👩\u{200d}👧|".as_bytes()),
            ],
        ),
        (
            "scroll_region_and_erase",
            (6, 5),
            vec![
                Feed(b"1\r\n2\r\n3\r\n4\r\n5"),
                Feed(b"\x1b[2;4r\x1b[4;1H\nX"),
                Feed(b"\x1b[r\x1b[1;1H\x1b[2K\x1b[5;3H\x1b[1J"),
            ],
        ),
        (
            "modes_and_cursor",
            (10, 3),
            vec![
                Feed(b"main"),
                Feed(b"\x1b[?1049h\x1b[?1h\x1b=\x1b[?2004h\x1b[?1000h\x1b[?1006h\x1b[>1u"),
                Feed(b"alt\x1b[5 q\x1b[?25l"),
                Feed(b"\x1b[?1049l\x1b[?1l\x1b>\x1b[?2004l\x1b[?1000l\x1b[?1006l\x1b[<u\x1b[?25h\x1b[2 q"),
            ],
        ),
        (
            "resize_reflows",
            (10, 3),
            vec![
                Feed(b"0123456789abcdef"),
                Resize(6, 4),
                Feed(b"!"),
                Resize(20, 2),
            ],
        ),
        (
            // The alternate screen does not reflow: narrowing it cuts a
            // wide character at the edge, widening leaves half of one.
            // Rows stay exactly as wide as the screen.
            "alt_screen_cuts_wide",
            (14, 2),
            vec![
                Feed("\x1b[?1049h中文中文a 中文".as_bytes()),
                Resize(7, 3),
                Feed(b" "),
                Resize(8, 2),
            ],
        ),
        (
            // What herdr sends first on attach: a cancel, a soft reset and
            // every input mode off, then the screen.
            "herdr_paint",
            (20, 3),
            vec![
                Feed(b"stale\x1b[?1h"),
                Feed(
                    b"\x18\x1b[!p\x1b[?2026l\x1b[?9l\x1b[?1000l\x1b[?1001l\x1b[?1002l\
                      \x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\
                      \x1b[?2004l\x1b[?1l\x1b[?66l\x1b[?2031l\x1b[H\x1b[2J\
                      \x1b[32m$\x1b[0m ls\r\n",
                ),
            ],
        ),
    ];
    cases.extend(image_cases());
    cases
}

fn image_cases() -> Vec<(&'static str, (u16, u16), Vec<Step>)> {
    vec![(
        // Kitty: a grey pixel over 2×1 cells, again over placeholder
        // cells (sent blank), then the placements deleted.
        "kitty_images",
        (8, 3),
        vec![
            Feed(b"\x1b_Ga=T,i=1,f=24,s=1,v=1,c=2,r=1,q=2;gICA\x1b\\"),
            Feed(
                "\r\n\x1b_Ga=T,U=1,i=2,f=24,s=1,v=1,c=2,r=1,q=2;gICA\x1b\\\
                     \x1b[38;5;2m\u{10EEEE}\u{305}\u{305}\u{10EEEE}\x1b[0m"
                    .as_bytes(),
            ),
            Feed(b"\x1b_Ga=d,d=A,q=2\x1b\\"),
        ],
    )]
}

fn escaped(bytes: &[u8]) -> String {
    bytes.escape_ascii().to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn run(size: (u16, u16), steps: &[Step]) -> String {
    let mut vt = GhosttyEngine::new(
        TermId(7),
        size.0,
        size.1,
        term_vt::Config::new(testkit::TERM_PROFILE),
    );
    let mut receiver = Terminal::default();
    let mut out = String::new();
    let mut sent = None;
    let frame_of = |vt: &mut GhosttyEngine, sent: Option<u64>| match sent {
        None => Some(TermFrame::Snapshot(vt.snapshot())),
        Some(sent) => vt.frame_since(sent),
    };
    let _ = writeln!(out, "start {}x{}", size.0, size.1);
    let initial = frame_of(&mut vt, sent).expect("first frame");
    for (i, step) in std::iter::once(None)
        .chain(steps.iter().map(Some))
        .enumerate()
    {
        let frame = match step {
            None => Some(initial.clone()),
            Some(Feed(bytes)) => {
                let _ = writeln!(out, "\n## {i}: feed {}", escaped(bytes));
                vt.feed(bytes);
                frame_of(&mut vt, sent)
            }
            Some(Resize(cols, rows)) => {
                let _ = writeln!(out, "\n## {i}: resize {cols}x{rows}");
                vt.resize(*cols, *rows);
                frame_of(&mut vt, sent)
            }
        };
        let Some(frame) = frame else {
            out.push_str("no frame\n");
            continue;
        };
        let _ = match &frame {
            TermFrame::Snapshot(s) => writeln!(out, "snapshot {}", s.frame_no),
            TermFrame::Diff(d) => writeln!(
                out,
                "diff {} -> {} rows {:?}",
                d.base_frame,
                d.frame_no,
                d.changed.iter().map(|c| c.index).collect::<Vec<_>>()
            ),
            TermFrame::Lines(l) => writeln!(out, "part of {}", l.frame_no),
        };
        let _ = writeln!(out, "wire {}", hex(&postcard::to_allocvec(&frame).unwrap()));
        sent = Some(match &frame {
            TermFrame::Snapshot(s) => s.frame_no,
            TermFrame::Diff(d) => d.frame_no,
            TermFrame::Lines(l) => l.frame_no,
        });
        common::apply(&mut receiver, frame);
        let screen = receiver.screen().unwrap();
        out.push_str(&common::render(screen));
        for image in &screen.images {
            let key = hex(&image.key.0[..4]);
            let (s, c) = (image.source, image.clip);
            let _ = writeln!(
                out,
                "image {key}… {}x{} [{},{} {}x{}] at {},{} {}x{} in {},{} {}x{} {:?}",
                image.image_width,
                image.image_height,
                s.x,
                s.y,
                s.width,
                s.height,
                image.x,
                image.y,
                image.width,
                image.height,
                c.col,
                c.row,
                c.cols,
                c.rows,
                image.layer,
            );
        }
        // The receiver draws exactly what the engine holds.
        let own = Terminal::default()
            .apply(TermFrame::Snapshot(vt.snapshot()))
            .0;
        assert_eq!(common::drawn(screen), common::drawn(own.screen().unwrap()));
    }
    out
}

#[test]
fn frames_match_the_golden_vectors() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let bless = std::env::var_os("COLLIE_BLESS").is_some();
    let mut failed = String::new();
    for (name, size, steps) in cases() {
        let actual = run(size, &steps);
        let path = dir.join(format!("{name}.txt"));
        if bless {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, &actual).unwrap();
            continue;
        }
        let expected = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e} (bless with COLLIE_BLESS=1)", path.display()));
        if expected != actual {
            let _ = write!(
                failed,
                "\n--- {name}: expected\n{expected}\n--- actual\n{actual}"
            );
        }
    }
    assert!(failed.is_empty(), "golden vectors differ:{failed}");
}
