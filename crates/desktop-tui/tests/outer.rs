//! The desktop's images as a terminal with Kitty graphics takes them:
//! Ghostty, standing for the outer terminal, is fed what the desktop sends
//! and the placeholder cells it paints, and draws the image there.

use std::fmt::Write as _;
use std::time::Instant;

use core_ports::{PixelFormat, TermPixels, VtEngine as _};
use core_schema::ids::{ImageKey, TermId};
use core_schema::term::{CellRect, ImageDraw, ImageLayer, ImageRect};
use desktop_tui::outer::{self, ImageCells, Images, Outer};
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

#[test]
fn ghostty_draws_the_desktops_image_over_its_placeholders() {
    term_vt::ghostty_ready();
    let pixels = TermPixels {
        width: 2,
        height: 1,
        format: PixelFormat::Rgb,
        pixels: vec![0x80, 0x80, 0x80, 0xff, 0xff, 0xff].into(),
    };
    let png = outer::encode(&pixels).unwrap();
    let inner = GhosttyEngine::new(TermId(1), 10, 4, Config::new()).snapshot();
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
    assert_eq!(images.plan(&[draw], inner.cell_px, now).1, [draw.key]);
    images.encoded(draw.key, Some(&png));
    let (cells, _) = images.plan(&[draw], inner.cell_px, now);
    assert!(matches!(cells[..], [ImageCells::Placeholder { .. }]));

    let area = Rect::new(0, 0, 10, 4);
    let mut buffer = Buffer::empty(area);
    outer::paint(&mut buffer, area, &inner, &cells);
    let mut outside = GhosttyEngine::new(TermId(2), 10, 4, Config::new());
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
