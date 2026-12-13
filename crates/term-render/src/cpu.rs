//! The picture drawn on the CPU (design §9, last fallback): the same quads,
//! atlas pages and images as the GPU, sampled and blended the same way,
//! into premultiplied RGBA. Only the bands of rows that changed are drawn
//! again, each in the GPU's order: images below the backgrounds, the
//! backgrounds, images below the text, the text, images above it, the
//! overlay.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "picture pixels: pixel sizes and positions stay far below 2^23"
)]

use core_schema::term::ImageLayer;

use crate::atlas::Upload;
use crate::color::Rgb;
use crate::image::{Look, Shown, sampling};
use crate::layout::{COLOR, Layout, MASK, Quad, SOLID};
use crate::raster::Kind;

/// Premultiplied RGBA pixels, row by row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub(crate) struct Canvas {
    pub(crate) picture: Picture,
    side: u32,
    masks: Vec<Vec<u8>>,
    colors: Vec<Vec<u8>>,
}

impl std::fmt::Debug for Canvas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Canvas")
            .field("width", &self.picture.width)
            .field("height", &self.picture.height)
            .finish_non_exhaustive()
    }
}

/// Where the grid sits on the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Place {
    pub(crate) x: f32,
    pub(crate) y: f32,
}

impl Canvas {
    pub(crate) fn new(width: u32, height: u32, side: u32) -> Self {
        Self {
            picture: Picture {
                width,
                height,
                pixels: vec![0; (width * height * 4) as usize],
            },
            side,
            masks: Vec::new(),
            colors: Vec::new(),
        }
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        self.picture = Picture {
            width,
            height,
            pixels: vec![0; (width * height * 4) as usize],
        };
    }

    /// The atlas was emptied: its pages go too.
    pub(crate) fn forget_pages(&mut self, side: u32) {
        self.side = side;
        self.masks.clear();
        self.colors.clear();
    }

    pub(crate) fn upload(&mut self, uploads: &[Upload]) {
        for up in uploads {
            let (pages, bytes) = match up.kind {
                Kind::Mask => (&mut self.masks, 1),
                Kind::Color => (&mut self.colors, 4),
            };
            let page = up.page as usize;
            if pages.len() <= page {
                pages.resize(page + 1, Vec::new());
            }
            let side = self.side as usize;
            if pages[page].is_empty() {
                pages[page] = vec![0; side * side * bytes];
            }
            let w = up.bitmap.w as usize * bytes;
            for row in 0..up.bitmap.h as usize {
                let from = &up.bitmap.pixels[row * w..(row + 1) * w];
                let at = ((up.y as usize + row) * side + up.x as usize) * bytes;
                pages[page][at..at + w].copy_from_slice(from);
            }
        }
    }

    /// Draws `rows` again (all of them when `None`), with `images` and the
    /// overlay; everything outside the grid is the background.
    pub(crate) fn draw(
        &mut self,
        layout: &Layout,
        rows: Option<&[usize]>,
        (cell_h, place): (u32, Place),
        bg: Rgb,
        images: &[Shown],
    ) {
        let all: Vec<usize>;
        let rows = if let Some(rows) = rows {
            rows
        } else {
            self.fill(0, self.picture.height, bg);
            all = (0..layout.rows()).collect();
            &all
        };
        for &row in rows {
            let top = place.y + (row as u32 * cell_h) as f32;
            let (y0, y1) = (
                top.max(0.0) as u32,
                ((top + cell_h as f32).max(0.0) as u32).min(self.picture.height),
            );
            if y0 >= y1 {
                continue;
            }
            self.fill(y0, y1, bg);
            let (under, over) = layout.parts(row);
            let band = (y0, y1);
            self.images(images, ImageLayer::BelowBackground, place, band);
            for q in under {
                self.quad(q, place, band);
            }
            self.images(images, ImageLayer::BelowText, place, band);
            for q in over {
                self.quad(q, place, band);
            }
            self.images(images, ImageLayer::AboveText, place, band);
            for q in layout.overlay() {
                self.quad(q, place, band);
            }
        }
    }

    fn fill(&mut self, y0: u32, y1: u32, bg: Rgb) {
        let px = [bg.0[0], bg.0[1], bg.0[2], 255];
        let w = self.picture.width as usize;
        for p in self.picture.pixels[y0 as usize * w * 4..y1 as usize * w * 4]
            .as_chunks_mut::<4>()
            .0
        {
            *p = px;
        }
    }

    /// Blends one quad over the picture, inside rows `y0..y1` only.
    #[expect(
        clippy::many_single_char_names,
        reason = "geometry and colour channels"
    )]
    fn quad(&mut self, q: &Quad, place: Place, (y0, y1): (u32, u32)) {
        let x = (q.rect[0] + place.x).round() as i64;
        let y = (q.rect[1] + place.y).round() as i64;
        let (w, h) = (q.rect[2] as i64, q.rect[3] as i64);
        let (width, side) = (i64::from(self.picture.width), self.side as usize);
        let cx0 = x.max(0);
        let cx1 = (x + w).min(width);
        let cy0 = y.max(i64::from(y0));
        let cy1 = (y + h).min(i64::from(y1));
        let [r, g, b, a] = q.color.to_le_bytes();
        let kind = q.what & 0xff;
        let page = (q.what >> 8) as usize;
        for py in cy0..cy1 {
            for px in cx0..cx1 {
                let (u, v) = (
                    (q.uv[0] as i64 + px - x) as usize,
                    (q.uv[1] as i64 + py - y) as usize,
                );
                let src = match kind {
                    SOLID => premultiply([r, g, b], a),
                    MASK => {
                        let cov = self.masks.get(page).map_or(0, |p| p[v * side + u]);
                        premultiply([r, g, b], mul(a, cov))
                    }
                    COLOR => {
                        let Some(p) = self.colors.get(page) else {
                            continue;
                        };
                        let at = (v * side + u) * 4;
                        [
                            mul(p[at], a),
                            mul(p[at + 1], a),
                            mul(p[at + 2], a),
                            mul(p[at + 3], a),
                        ]
                    }
                    _ => continue,
                };
                let at = ((py * width + px) * 4) as usize;
                let dst = &mut self.picture.pixels[at..at + 4];
                let keep = 255 - src[3];
                for c in 0..4 {
                    dst[c] = src[c].saturating_add(mul(dst[c], keep));
                }
            }
        }
    }
}

impl Canvas {
    fn images(&mut self, images: &[Shown], layer: ImageLayer, place: Place, band: (u32, u32)) {
        for shown in images.iter().filter(|s| s.placed.layer == layer) {
            self.image(shown, place, band);
        }
    }

    /// Blends one image, or its block, inside rows `y0..y1` only: each
    /// pixel whose centre is in it, sampled where that centre falls.
    #[expect(
        clippy::many_single_char_names,
        reason = "geometry and colour channels"
    )]
    fn image(&mut self, shown: &Shown, place: Place, (y0, y1): (u32, u32)) {
        let [x, y, w, h] = shown.placed.rect;
        let (x, y) = (x + place.x, y + place.y);
        let [u0, v0, u1, v1] = shown.placed.uv;
        // Pixels whose centres are inside: from ceil(edge - 0.5).
        let first = |edge: f32| (edge - 0.5).ceil().max(0.0) as u32;
        let (cx0, cx1) = (first(x), first(x + w).min(self.picture.width));
        let (cy0, cy1) = (first(y).max(y0), first(y + h).min(y1));
        let width = self.picture.width as usize;
        let level = match &shown.look {
            Look::Bitmap(bitmap) => {
                let (level, nearest) = sampling(&shown.placed, bitmap, shown.image_width, 1.0);
                Some((&bitmap.levels[level], nearest))
            }
            Look::Block(_) => None,
        };
        for py in cy0..cy1 {
            let v = v0 + ((py as f32 + 0.5 - y) / h) * (v1 - v0);
            for px in cx0..cx1 {
                let src = match (level, &shown.look) {
                    (Some((level, nearest)), _) => {
                        let u = u0 + ((px as f32 + 0.5 - x) / w) * (u1 - u0);
                        level
                            .sample(u, v, nearest)
                            .map(|c| c.round().clamp(0.0, 255.0) as u8)
                    }
                    (None, Look::Block(color)) => {
                        let [r, g, b, a] = color.0;
                        premultiply([r, g, b], a)
                    }
                    (None, Look::Bitmap(_)) => continue,
                };
                let at = (py as usize * width + px as usize) * 4;
                let dst = &mut self.picture.pixels[at..at + 4];
                let keep = 255 - src[3];
                for c in 0..4 {
                    dst[c] = src[c].saturating_add(mul(dst[c], keep));
                }
            }
        }
    }
}

/// `a × b / 255`, rounded.
fn mul(a: u8, b: u8) -> u8 {
    let p = u32::from(a) * u32::from(b) + 128;
    u8::try_from((p + (p >> 8)) >> 8).unwrap_or(u8::MAX)
}

fn premultiply([r, g, b]: [u8; 3], a: u8) -> [u8; 4] {
    [mul(r, a), mul(g, a), mul(b, a), a]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::{Kit, line, screen};
    use crate::layout::{Layout, Overlay};

    #[test]
    fn mul_is_exact_at_the_ends() {
        assert_eq!(mul(255, 255), 255);
        assert_eq!(mul(255, 0), 0);
        assert_eq!(mul(128, 255), 128);
        assert_eq!(mul(255, 128), 128);
    }

    #[test]
    fn a_row_is_drawn_again_alone() {
        let mut kit = Kit::new();
        let mut layout = Layout::default();
        let s = screen(vec![line("ab", 4), line("cd", 4)], 4, vec![]);
        let overlay = Overlay::default();
        layout.build(crate::layout::Grid::live(&s), &overlay, &mut kit.tools());
        let m = kit.fonts.metrics;
        let mut canvas = Canvas::new(4 * m.cell_w, 2 * m.cell_h, kit.atlas.side());
        canvas.upload(&kit.atlas.take_uploads());
        canvas.draw(
            &layout,
            None,
            (m.cell_h, Place::default()),
            kit.theme.bg,
            &[],
        );
        let before = canvas.picture.clone();
        // Text is drawn: some pixels are neither background nor transparent.
        let bg = [kit.theme.bg.0[0], kit.theme.bg.0[1], kit.theme.bg.0[2], 255];
        assert!(before.pixels.chunks(4).any(|p| p != bg));
        assert!(before.pixels.chunks(4).all(|p| p[3] == 255));
        // Drawing row 1 again changes nothing else.
        canvas.draw(
            &layout,
            Some(&[1]),
            (m.cell_h, Place::default()),
            kit.theme.bg,
            &[],
        );
        assert_eq!(canvas.picture, before);
    }
}
