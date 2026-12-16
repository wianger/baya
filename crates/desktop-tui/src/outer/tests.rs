use super::*;
use core_schema::term::{Cell, CellWidth, ImageLayer, ImageRect, Run};

fn draw(key: u8, (col, row, cols, rows): (u16, i32, u16, u16)) -> ImageDraw {
    ImageDraw {
        key: ImageKey([key; 32]),
        image_width: 80,
        image_height: 60,
        source: ImageRect {
            x: 0,
            y: 0,
            width: 80,
            height: 60,
        },
        x: i32::from(col) * 10,
        y: row * 20,
        width: u32::from(cols) * 10,
        height: u32::from(rows) * 20,
        clip: CellRect {
            col,
            row,
            cols,
            rows,
        },
        layer: ImageLayer::AboveText,
    }
}

const PX: CellPx = CellPx {
    width: 10,
    height: 20,
};

/// Terminal 1's screen through attachment 1, drawing `draws`.
fn one(draws: &[ImageDraw]) -> [OnScreen<'_>; 1] {
    [OnScreen {
        term: TermId(1),
        attach: 1,
        images: draws,
        cell_px: PX,
    }]
}

/// `draw`'s part on that screen, to read and encode.
fn job(draw: ImageDraw) -> Job {
    (TermId(1), 1, (draw.key, draw.source))
}

/// The cells planned for that screen.
fn cells(planned: Vec<(TermId, Vec<ImageCells>)>) -> Vec<ImageCells> {
    planned.into_iter().next().map_or_else(Vec::new, |p| p.1)
}

/// Every image let go of: none left in the terminal for the next test.
fn gone(images: &mut Images, at: Instant) {
    images.plan(&[], at);
    images.expire(at + KEEP);
}

/// A screen `cols` wide, its first row reading `text`.
fn screen(cols: u16, rows: u16, text: &str) -> TermSnapshot {
    let blank_row = Row {
        runs: vec![Run {
            cell: Cell {
                grapheme: String::new(),
                width: CellWidth::Narrow,
                style: core_schema::ids::StyleId(0),
            },
            count: cols,
        }],
        wrapped: false,
        links: Vec::new(),
    };
    let mut snapshot = TermSnapshot {
        term_id: TermId(1),
        frame_no: 1,
        cols,
        rows,
        cursor: core_schema::term::Cursor {
            col: 0,
            row: 0,
            visible: false,
            blinking: false,
            shape: core_schema::term::CursorShape::Block,
        },
        modes: core_schema::term::TermModes {
            bits: 0,
            kitty_keyboard: 0,
        },
        history: core_schema::term::History {
            generation: 0,
            first: core_schema::term::RowId(0),
            top: core_schema::term::RowId(0),
            image_rev: 0,
        },
        styles: Vec::new(),
        lines: vec![blank_row; usize::from(rows)],
        cell_px: PX,
        images: Vec::new(),
    };
    let mut runs: Vec<Run> = text
        .chars()
        .map(|c| Run {
            cell: Cell {
                grapheme: c.to_string(),
                width: CellWidth::Narrow,
                style: core_schema::ids::StyleId(0),
            },
            count: 1,
        })
        .collect();
    let used = u16::try_from(text.chars().count()).unwrap();
    runs.push(Run {
        cell: Cell {
            grapheme: String::new(),
            width: CellWidth::Narrow,
            style: core_schema::ids::StyleId(0),
        },
        count: cols - used,
    });
    runs.retain(|r| r.count > 0);
    snapshot.lines[0].runs = runs;
    snapshot
}

fn outer_of(bytes: &[u8]) -> Option<Outer> {
    probed(bytes, false).map(|p| p.outer)
}

#[test]
fn kitty_and_ghostty_draw_placeholders_others_get_labels() {
    let kitty = b"\x1b_Gi=31;OK\x1b\\\x1bP>|kitty(0.42.1)\x1b\\\x1b[?0u\x1b[?62;c";
    assert_eq!(outer_of(kitty), Some(Outer::Kitty));
    let ghostty = b"\x1b_Gi=31;OK\x1b\\\x1bP>|ghostty 1.3.0\x1b\\\x1b[?62;22c";
    assert_eq!(outer_of(ghostty), Some(Outer::Kitty));
    // Graphics, but no placeholders.
    let wezterm = b"\x1b_Gi=31;OK\x1b\\\x1bP>|WezTerm 2025\x1b\\\x1b[?65;4c";
    assert_eq!(outer_of(wezterm), Some(Outer::Text));
    assert_eq!(outer_of(b"\x1b[?1;2c"), Some(Outer::Text));
    // Not answered whole yet.
    assert_eq!(outer_of(&kitty[..kitty.len() - 1]), None);
}

#[test]
fn keyboard_flags_are_heard_and_keys_typed_meanwhile_are_kept_in_order() {
    let said = probed(b"q\x1b[?1u\x1b_Gi=31;EINVAL\x1b\\\x11\x1b[?62;c", false).unwrap();
    assert!(said.kitty_keys);
    assert_eq!(said.outer, Outer::Text);
    assert_eq!(said.typed, b"q\x11");
    // A silent terminal: nothing answered, the keys are still the user's.
    let silent = probed(b"ab\x1b", true).unwrap();
    assert!(!silent.kitty_keys);
    assert_eq!(silent.typed, b"ab\x1b");
    assert_eq!(probed(b"ab\x1b", false), None);
    // A CSI that answers nothing is typed, as an arrow key is.
    assert_eq!(probed(b"\x1b[?62c", false).unwrap().typed, b"");
}

#[test]
fn an_image_is_sent_once_placed_per_size_and_deleted_when_long_gone() {
    let mut images = Images::new(Outer::Kitty);
    let t0 = Instant::now();
    let first = draw(1, (2, 1, 3, 2));
    let (planned, encode) = images.plan(&one(&[first]), t0);
    assert_eq!((cells(planned), encode), (Vec::new(), vec![job(first)]));
    // Asked again before it is encoded: not again.
    assert_eq!(images.plan(&one(&[first]), t0).1, []);
    images.encoded(job(first), Some(&[1, 2, 3]));
    assert!(images.flush());
    let sent = String::from_utf8(images.take_output()).unwrap();
    assert_eq!(sent, "\x1b_Ga=t,f=100,t=d,i=1,q=2,m=0;AQID\x1b\\");
    let planned = cells(images.plan(&one(&[first]), t0).0);
    assert_eq!(
        planned,
        [ImageCells::Placeholder {
            id: 1,
            placement: 1,
            col: 2,
            row: 1,
            clip: first.clip,
        }]
    );
    let placed = String::from_utf8(images.take_output()).unwrap();
    assert_eq!(placed, "\x1b_Ga=p,U=1,i=1,p=1,c=3,r=2,q=2\x1b\\");
    // The same size again: no new placement; another size: one more.
    images.plan(&one(&[first]), t0);
    assert_eq!(images.take_output(), b"");
    let wider = draw(1, (0, 0, 6, 2));
    images.plan(&one(&[wider]), t0);
    assert!(
        String::from_utf8(images.take_output())
            .unwrap()
            .contains("p=2,c=6,r=2")
    );
    // Not drawn for a while: deleted.
    images.plan(&[], t0);
    images.expire(t0 + KEEP);
    assert_eq!(images.take_output(), b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\");
}

#[test]
fn a_large_image_goes_in_chunks_and_one_too_large_is_a_label() {
    let mut images = Images::new(Outer::Kitty);
    let now = Instant::now();
    let big = draw(2, (0, 0, 2, 1));
    images.plan(&one(&[big]), now);
    images.encoded(job(big), Some(&vec![0; 6000]));
    images.flush();
    let sent = String::from_utf8(images.take_output()).unwrap();
    assert_eq!(sent.matches("\x1b_G").count(), 2);
    assert!(sent.contains(",m=1;"));
    assert!(sent.contains("\x1b_Gq=2,m=0;"));
    let refused = draw(3, (0, 0, 2, 1));
    images.plan(&one(&[refused]), now);
    images.encoded(job(refused), None);
    let (planned, encode) = images.plan(&one(&[refused]), now);
    assert_eq!(encode, []);
    assert!(matches!(cells(planned)[..], [ImageCells::Label { .. }]));
    gone(&mut images, now);
    assert!(
        String::from_utf8(images.take_output())
            .unwrap()
            .contains("a=d,d=I")
    );
}

#[test]
fn placeholders_take_only_blank_cells_numbered_from_the_image() {
    let s = screen(6, 3, "ab");
    let mut buffer = Buffer::empty(Rect::new(0, 0, 8, 4));
    let area = Rect::new(1, 1, 6, 3);
    let cells = ImageCells::Placeholder {
        id: 0x01_02_03,
        placement: 7,
        col: 0,
        row: -1,
        clip: CellRect {
            col: 0,
            row: -1,
            cols: 3,
            rows: 3,
        },
    };
    paint(&mut buffer, area, &s, &[cells]);
    // Row 0 is the image's second: "ab" stays, the third cell is its.
    assert_eq!(buffer[(1, 1)].symbol(), " ");
    let third = &buffer[(3, 1)];
    assert_eq!(
        third.symbol(),
        format!("\u{10EEEE}{}{}", DIACRITICS[1], DIACRITICS[2])
    );
    assert_eq!(third.fg, Color::Rgb(1, 2, 3));
    assert_eq!(third.underline_color, Color::Rgb(0, 0, 7));
    assert_eq!(
        buffer[(1, 2)].symbol(),
        format!("\u{10EEEE}{}{}", DIACRITICS[2], DIACRITICS[0])
    );
    // Past its clip, nothing.
    assert_eq!(buffer[(4, 2)].symbol(), " ");
}

#[test]
fn a_label_is_boxed_when_it_has_room() {
    let s = screen(20, 4, "");
    let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 4));
    let area = Rect::new(0, 0, 20, 4);
    let label = |cols, rows| ImageCells::Label {
        clip: CellRect {
            col: 0,
            row: 0,
            cols,
            rows,
        },
        width: 800,
        height: 600,
    };
    paint(&mut buffer, area, &s, &[label(16, 3)]);
    let line = |y: u16| {
        (0..20)
            .map(|x| buffer[(x, y)].symbol().to_owned())
            .collect::<String>()
    };
    assert_eq!(line(0), "┌──────────────┐    ");
    assert_eq!(line(1), "│[img 800×600] │    ");
    assert_eq!(line(2), "└──────────────┘    ");
    assert!(buffer[(1, 1)].modifier.contains(Modifier::DIM));
    let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 4));
    paint(&mut buffer, area, &s, &[label(6, 1)]);
    assert_eq!(
        (0..8)
            .map(|x| buffer[(x, 0)].symbol().to_owned())
            .collect::<String>(),
        "[img 8  "
    );
}

#[test]
fn each_part_is_its_own_image_and_old_ones_go_past_the_cap() {
    let mut images = Images::new(Outer::Kitty);
    let t0 = Instant::now();
    let whole = draw(4, (0, 0, 2, 1));
    let mut half = whole;
    half.source.width = 40;
    let (_, encode) = images.plan(&one(&[whole, half]), t0);
    assert_eq!(encode, [job(whole), job(half)]);
    images.encoded(job(whole), Some(&[1]));
    images.encoded(job(half), Some(&[2]));
    images.flush();
    let planned = cells(images.plan(&one(&[whole, half]), t0).0);
    let ids: Vec<u32> = planned
        .iter()
        .filter_map(|c| match c {
            ImageCells::Placeholder { id, .. } => Some(*id),
            ImageCells::Label { .. } => None,
        })
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    images.take_output();
    // Past the count, those undrawn longest go: these two.
    for n in 0..SENT_COUNT {
        let mut other = draw(9, (0, 0, 2, 1));
        other.source.x = u32::try_from(n).unwrap();
        other.source.width = 1;
        let at = t0 + Duration::from_millis(1 + u64::try_from(n).unwrap());
        images.plan(&one(&[other]), at);
        images.encoded(job(other), Some(&[3]));
        images.flush();
    }
    let out = String::from_utf8(images.take_output()).unwrap();
    for id in ids {
        assert!(out.contains(&format!("a=d,d=I,i={id},")), "{out}");
    }
    gone(&mut images, t0 + Duration::from_secs(1));
    images.take_output();
}

/// More parts in view than the terminal keeps: the first, top to bottom
/// and left to right, are sent once (two read at a time) and stay, frame
/// after frame; the rest are labels.
#[test]
fn more_images_in_view_than_kept_show_the_same_ones_every_frame() {
    let mut images = Images::new(Outer::Kitty);
    let t0 = Instant::now();
    let extra = 6;
    let all: Vec<ImageDraw> = (0..SENT_COUNT + extra)
        .map(|n| {
            let n = u16::try_from(n).unwrap();
            let mut part = draw(5, (n % 10, i32::from(n / 10), 1, 1));
            part.source.x = u32::from(n);
            part.source.width = 1;
            part
        })
        // Drawn in no particular order.
        .rev()
        .collect();
    let mut asked = Vec::new();
    loop {
        let (_, encode) = images.plan(&one(&all), t0);
        assert!(encode.len() <= JOBS_AT_ONCE);
        if encode.is_empty() {
            break;
        }
        for part in encode {
            asked.push(part);
            images.encoded(part, Some(&[1]));
        }
        images.flush();
    }
    assert_eq!(asked.len(), SENT_COUNT);
    // The last row's are left out.
    assert!(
        asked
            .iter()
            .all(|p| p.2.1.x < u32::try_from(SENT_COUNT).unwrap())
    );
    images.take_output();
    // Placed, then nothing more is written: nothing deleted, nothing sent
    // again.
    for frame in 1..5 {
        let (planned, encode) = images.plan(&one(&all), t0 + Duration::from_millis(frame));
        assert_eq!(encode, []);
        let out = String::from_utf8(images.take_output()).unwrap();
        assert_eq!(out, "", "frame {frame}");
        let labels = cells(planned)
            .iter()
            .filter(|c| matches!(c, ImageCells::Label { .. }))
            .count();
        assert_eq!(labels, extra);
    }
    gone(&mut images, t0 + Duration::from_secs(1));
    images.take_output();
}

#[test]
fn keys_typed_during_the_probe_are_keys() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    assert_eq!(
        typed_keys("中\x11\r\x1b[A\x1b[200~\x1b".as_bytes()),
        [
            KeyEvent::from(KeyCode::Char('中')),
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
            KeyEvent::from(KeyCode::Enter),
            KeyEvent::from(KeyCode::Up),
            KeyEvent::from(KeyCode::Esc),
        ]
    );
}
