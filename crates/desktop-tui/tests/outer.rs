//! The desktop's images as a terminal with Kitty graphics takes them:
//! Ghostty, standing for the outer terminal, is fed what the desktop sends
//! and the placeholder cells it paints, and draws the image there.

use std::fmt::Write as _;
use std::time::Instant;

use core_ports::{PixelFormat, TermPixels, VtEngine as _};
use core_schema::ids::{ImageKey, TermId};
use core_schema::term::{CellRect, ImageDraw, ImageLayer, ImageRect};
use desktop_tui::outer::{self, ImageCells, Images, OnScreen, Outer};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use term_vt::{Config, GhosttyEngine};

/// `buffer` as a terminal is sent it: each cell placed, with its colour
/// and underline colour.
fn sent(buffer: &Buffer) -> Vec<u8> {
    let mut out = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            let cell = &buffer[(x, y)];
            let _ = write!(out, "\x1b[{};{}H\x1b[0m", y + 1, x + 1);
            if let Color::Rgb(r, g, b) = cell.fg {
                let _ = write!(out, "\x1b[38;2;{r};{g};{b}m");
            }
            if let Color::Rgb(r, g, b) = cell.underline_color {
                let _ = write!(out, "\x1b[58;2;{r};{g};{b}m");
            }
            out.push_str(cell.symbol());
        }
    }
    out.into_bytes()
}

/// Terminal 1's screen through attachment 1, drawing `draws`.
fn on(draws: &[ImageDraw], cell_px: core_schema::term::CellPx) -> [OnScreen<'_>; 1] {
    [OnScreen {
        term: TermId(1),
        attach: 1,
        images: draws,
        cell_px,
    }]
}

/// The cells planned for the one screen.
fn cells_of(planned: Vec<(TermId, Vec<ImageCells>)>) -> Vec<ImageCells> {
    planned.into_iter().next().map_or_else(Vec::new, |p| p.1)
}

fn whole(width: u32, height: u32) -> ImageRect {
    ImageRect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

/// The right half of an 8×4 image, drawn over four cells: Ghostty shows
/// exactly that half, which the desktop cut out (a virtual placement shows
/// its image whole, whatever part it names).
#[test]
fn ghostty_shows_only_the_part_the_desktop_draws() {
    term_vt::ghostty_ready();
    let pixels = TermPixels {
        width: 8,
        height: 4,
        format: PixelFormat::Gray,
        pixels: (0..32u8).collect::<Vec<u8>>().into(),
    };
    let right = ImageRect {
        x: 4,
        y: 0,
        width: 4,
        height: 4,
    };
    let png = outer::encode(&pixels, right).unwrap();
    let inner = GhosttyEngine::new(TermId(1), 10, 4, Config::new(testkit::TERM_PROFILE)).snapshot();
    let draw = ImageDraw {
        key: ImageKey([8; 32]),
        image_width: 8,
        image_height: 4,
        source: right,
        x: 0,
        y: 0,
        width: 40,
        height: 20,
        clip: CellRect {
            col: 0,
            row: 0,
            cols: 4,
            rows: 1,
        },
        layer: ImageLayer::AboveText,
    };
    let mut images = Images::new(Outer::Kitty);
    let now = Instant::now();
    images.plan(&on(&[draw], inner.cell_px), now);
    images.encoded((TermId(1), 1, (draw.key, right)), Some(&png));
    assert!(images.flush());
    let cells = cells_of(images.plan(&on(&[draw], inner.cell_px), now).0);
    let area = Rect::new(0, 0, 10, 4);
    let mut buffer = Buffer::empty(area);
    outer::paint(&mut buffer, area, &inner, &cells);
    let mut outside = GhosttyEngine::new(TermId(2), 10, 4, Config::new(testkit::TERM_PROFILE));
    outside.feed(&images.take_output());
    outside.feed(&sent(&buffer));
    let shown = outside.snapshot();
    assert_eq!(shown.images.len(), 1, "{:?}", shown.images);
    let got = outside.image(shown.images[0].key).unwrap();
    assert_eq!((got.width, got.height), (4, 4));
    let grey: Vec<u8> = got
        .pixels
        .chunks(got.format.channels())
        .map(|p| p[0])
        .collect();
    let wanted: Vec<u8> = (0..4u8)
        .flat_map(|y| (4..8u8).map(move |x| y * 8 + x))
        .collect();
    assert_eq!(grey, wanted);
}

#[test]
fn ghostty_draws_the_desktops_image_over_its_placeholders() {
    term_vt::ghostty_ready();
    let pixels = TermPixels {
        width: 2,
        height: 1,
        format: PixelFormat::Rgb,
        pixels: vec![0x80, 0x80, 0x80, 0xff, 0xff, 0xff].into(),
    };
    let png = outer::encode(&pixels, whole(2, 1)).unwrap();
    let inner = GhosttyEngine::new(TermId(1), 10, 4, Config::new(testkit::TERM_PROFILE)).snapshot();
    // Four cells across, from the second column of the second row.
    let draw = ImageDraw {
        key: ImageKey([7; 32]),
        image_width: 2,
        image_height: 1,
        source: ImageRect {
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        },
        x: 10,
        y: 20,
        width: 40,
        height: 20,
        clip: CellRect {
            col: 1,
            row: 1,
            cols: 4,
            rows: 1,
        },
        layer: ImageLayer::AboveText,
    };
    let mut images = Images::new(Outer::Kitty);
    let now = Instant::now();
    let job = (TermId(1), 1, (draw.key, draw.source));
    assert_eq!(images.plan(&on(&[draw], inner.cell_px), now).1, [job]);
    images.encoded(job, Some(&png));
    // Encoded, nothing over its cells until it is sent.
    assert_eq!(
        cells_of(images.plan(&on(&[draw], inner.cell_px), now).0),
        []
    );
    assert!(images.flush());
    let cells = cells_of(images.plan(&on(&[draw], inner.cell_px), now).0);
    assert!(matches!(cells[..], [ImageCells::Placeholder { .. }]));

    let area = Rect::new(0, 0, 10, 4);
    let mut buffer = Buffer::empty(area);
    outer::paint(&mut buffer, area, &inner, &cells);
    let mut outside = GhosttyEngine::new(TermId(2), 10, 4, Config::new(testkit::TERM_PROFILE));
    outside.feed(&images.take_output());
    outside.feed(&sent(&buffer));
    let shown = outside.snapshot();
    assert_eq!(shown.images.len(), 1, "{:?}", shown.images);
    let image = shown.images[0];
    assert_eq!((image.image_width, image.image_height), (2, 1));
    assert_eq!(image.clip, draw.clip);
    // Its pixels as sent; a PNG decodes with alpha.
    let got = outside.image(image.key).unwrap();
    assert_eq!(got.format, PixelFormat::Rgba);
    assert_eq!(
        got.pixels[..],
        [0x80, 0x80, 0x80, 0xff, 0xff, 0xff, 0xff, 0xff]
    );
}

/// An image `k`, whole, one cell on row `row`.
fn small(k: u8, row: i32) -> ImageDraw {
    ImageDraw {
        key: ImageKey([k; 32]),
        image_width: 10,
        image_height: 20,
        source: whole(10, 20),
        x: 0,
        y: row * 20,
        width: 10,
        height: 20,
        clip: CellRect {
            col: 0,
            row,
            cols: 1,
            rows: 1,
        },
        layer: ImageLayer::AboveText,
    }
}

const PX: core_schema::term::CellPx = core_schema::term::CellPx {
    width: 10,
    height: 20,
};

fn job(k: u8) -> outer::Job {
    (TermId(1), 1, (ImageKey([k; 32]), whole(10, 20)))
}

#[test]
fn two_parts_are_read_at_once_and_the_rest_wait_their_turn() {
    let draws = [small(1, 0), small(2, 1), small(3, 2)];
    let mut images = Images::new(Outer::Kitty);
    let now = Instant::now();
    let (planned, jobs) = images.plan(&on(&draws, PX), now);
    assert_eq!(jobs, [job(1), job(2)]);
    assert_eq!(cells_of(planned), []);
    // Asked once: still being read.
    assert_eq!(images.plan(&on(&draws, PX), now).1, []);
    images.encoded(job(1), Some(b"one"));
    assert_eq!(images.plan(&on(&draws, PX), now).1, [job(3)]);
    // Another terminal's image of the same key is a part of its own.
    let other = [OnScreen {
        term: TermId(2),
        attach: 1,
        images: &draws[..1],
        cell_px: PX,
    }];
    images.encoded(job(2), Some(b"two"));
    let (_, jobs) = images.plan(&other, now);
    assert_eq!(jobs, [(TermId(2), 1, (ImageKey([1; 32]), whole(10, 20)))]);
}

#[test]
fn a_part_no_longer_wanted_is_never_sent() {
    let draws = [small(1, 0), small(2, 1)];
    let mut images = Images::new(Outer::Kitty);
    let now = Instant::now();
    images.plan(&on(&draws, PX), now);
    // Encoded while shown, then hidden before a frame sent it.
    images.encoded(job(1), Some(b"one"));
    images.plan(&[], now);
    assert!(!images.flush());
    // Encoded once hidden: not even queued.
    images.encoded(job(2), Some(b"two"));
    assert!(!images.waiting());
    assert_eq!(images.take_output(), b"");
    // Through another attachment, it is read afresh.
    let again = [OnScreen {
        term: TermId(1),
        attach: 2,
        images: &draws,
        cell_px: PX,
    }];
    assert_eq!(images.plan(&again, now).1.len(), 2);
}

#[test]
fn a_frame_sends_what_fits_and_the_next_the_rest() {
    let draws = [small(1, 0), small(2, 1)];
    let mut images = Images::new(Outer::Kitty);
    let now = Instant::now();
    images.plan(&on(&draws, PX), now);
    let big = vec![0u8; outer::FRAME_BYTES * 3 / 4];
    images.encoded(job(1), Some(&big));
    images.encoded(job(2), Some(&big));
    assert!(images.flush());
    assert!(images.waiting());
    let first = images.take_output().len();
    assert!(first > big.len() && first < 2 * big.len(), "{first}");
    assert!(images.flush());
    assert!(!images.waiting());
    let cells = cells_of(images.plan(&on(&draws, PX), now).0);
    assert!(
        cells
            .iter()
            .all(|c| matches!(c, ImageCells::Placeholder { .. }))
    );
}

#[test]
fn an_image_on_a_still_screen_stays_and_one_undrawn_goes_in_time() {
    let draws = [small(1, 0)];
    let mut images = Images::new(Outer::Kitty);
    let start = Instant::now();
    images.plan(&on(&draws, PX), start);
    images.encoded(job(1), Some(b"one"));
    images.flush();
    images.plan(&on(&draws, PX), start);
    images.take_output();
    // Drawn all along, however long: never due to go.
    assert_eq!(images.due(), None);
    images.expire(start + outer::KEEP * 10);
    assert_eq!(images.take_output(), b"");
    // No longer drawn: it goes once undrawn for KEEP.
    let later = start + outer::KEEP;
    images.plan(&[], later);
    assert_eq!(images.due(), Some(later + outer::KEEP));
    images.expire(later + outer::KEEP / 2);
    assert_eq!(images.take_output(), b"");
    images.expire(later + outer::KEEP);
    assert!(
        String::from_utf8(images.take_output())
            .unwrap()
            .contains("a=d")
    );
    assert_eq!(images.due(), None);
}

#[test]
fn an_image_that_cannot_be_sent_is_a_label_and_not_asked_again() {
    let draws = [small(1, 0)];
    let mut images = Images::new(Outer::Kitty);
    let now = Instant::now();
    images.plan(&on(&draws, PX), now);
    images.encoded(job(1), None);
    let (planned, jobs) = images.plan(&on(&draws, PX), now);
    assert_eq!(jobs, []);
    assert!(matches!(cells_of(planned)[..], [ImageCells::Label { .. }]));
}
