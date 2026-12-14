//! Terminal images as drawn (design §9).
//!
//! - A fetched PNG becomes a [`Bitmap`] off the UI thread ([`decode`]):
//!   its size checked before anything is allocated, then read row by row,
//!   premultiplied and area-averaged straight into its size on the phone
//!   (at most twice the screen's long side), so it never takes more than
//!   that and a row; an interlaced PNG, whose rows come in passes, is read
//!   whole first. Then halved into mip levels down to a pixel.
//! - Each frame, the images over the rows in view are placed on the grid
//!   ([`place`]): host pixels scaled per axis to the view's cells (the
//!   program laid its images out on cells), clipped to their cells, their
//!   window and the grid, the image's part cut to match. The image's own
//!   size on the wire gives the texture coordinates, whatever size the
//!   bitmap was decoded at.
//! - A level is picked so the step down to the screen is less than two;
//!   enlarged past twice, an image is sampled nearest, so small images
//!   stay crisp. The GPU and the CPU sample alike ([`Level::sample`]).
//! - The renderer says which images it wants: those over the rows in view
//!   and a view's height either side, in view first. One not there
//!   [`BLOCK_AFTER`] after it was first wanted is drawn as a quiet block
//!   where it goes; one that failed leaves its cells as they are.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "image pixels: sizes and positions stay far below 2^23"
)]
#![expect(
    clippy::many_single_char_names,
    reason = "geometry and colour channels: x, y, w, h, u, v, r, g, b, a"
)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_schema::bulk::{MAX_IMAGE_PIXELS, image_fits};
use core_schema::ids::ImageKey;
use core_schema::term::{CellPx, ImageDraw, ImageLayer};

use crate::color::Rgba;

/// One mip level: premultiplied RGBA, row by row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Level {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// An image ready to draw: its levels, the first the largest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub levels: Vec<Level>,
}

impl Bitmap {
    /// The bytes it holds, every level.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.levels.iter().map(|l| l.pixels.len()).sum()
    }
}

/// Why an image cannot be drawn.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BadImage {
    #[error("{width}×{height} is too large to draw")]
    TooLarge { width: u32, height: u32 },
    #[error("not a PNG that can be read: {0}")]
    Unreadable(String),
}

/// `png` as a bitmap no larger than `long_side` on its longer side.
///
/// # Errors
/// It is not a PNG, or it would be too large.
pub fn decode(png: &[u8], long_side: u32) -> Result<Bitmap, BadImage> {
    // The decoder's own buffers: a row, or a whole frame when interlaced.
    let limits = png::Limits {
        bytes: usize::try_from(MAX_IMAGE_PIXELS * 4).unwrap_or(usize::MAX) + (1 << 20),
    };
    let mut decoder = png::Decoder::new_with_limits(std::io::Cursor::new(png), limits);
    let info = decoder.read_header_info().map_err(unreadable)?;
    let (width, height, interlaced) = (info.width, info.height, info.interlaced);
    if !image_fits(width, height) {
        return Err(BadImage::TooLarge { width, height });
    }
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().map_err(unreadable)?;
    let to = fitted(width, height, long_side.max(1));
    let top = if interlaced {
        whole(&mut reader, (width, height), to)?
    } else {
        let color = reader.output_color_type().0;
        let mut shrink = Shrink::new((width, height), to);
        while let Some(row) = reader.next_row().map_err(unreadable)? {
            let data = row.data();
            shrink.row(&premultiplied(data, color, data.len(), (width, 1)));
        }
        shrink.finish()
    };
    Ok(Bitmap { levels: mips(top) })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the decoder's error, as map_err gives it"
)]
fn unreadable(e: png::DecodingError) -> BadImage {
    BadImage::Unreadable(e.to_string())
}

/// An interlaced PNG, read whole, then brought to `to`.
fn whole<R: std::io::BufRead + std::io::Seek>(
    reader: &mut png::Reader<R>,
    (width, height): (u32, u32),
    to: (u32, u32),
) -> Result<Level, BadImage> {
    let size = reader
        .output_buffer_size()
        .ok_or(BadImage::TooLarge { width, height })?;
    let mut raw = vec![0; size];
    let frame = reader.next_frame(&mut raw).map_err(unreadable)?;
    raw.truncate(frame.buffer_size());
    let pixels = premultiplied(&raw, frame.color_type, frame.line_size, (width, height));
    drop(raw);
    let top = Level {
        width,
        height,
        pixels,
    };
    Ok(if to == (width, height) {
        top
    } else {
        resample(&top, to.0, to.1)
    })
}

/// Rows of premultiplied RGBA, area-averaged to a smaller size as they
/// come: each source pixel spans at most two target pixels across and two
/// target rows down, so two rows of sums are all it keeps.
struct Shrink {
    from: (u32, u32),
    to: (u32, u32),
    across: Vec<f32>,
    /// The sums of the target row being made, and of the next.
    rows: [Vec<f32>; 2],
    /// The target row `rows[0]` makes.
    first: u32,
    /// Source rows taken.
    taken: u32,
    out: Vec<u8>,
}

impl Shrink {
    fn new(from: (u32, u32), to: (u32, u32)) -> Self {
        let line = to.0 as usize * 4;
        Self {
            from,
            to,
            across: vec![0.0; line],
            rows: [vec![0.0; line], vec![0.0; line]],
            first: 0,
            taken: 0,
            out: Vec::with_capacity(line * to.1 as usize),
        }
    }

    /// The span `[a, b)` of one source unit in target units, split at the
    /// next whole target unit: the target it starts in, and the weights
    /// it gives that one and the next.
    fn split(a: f64, b: f64, last: u32) -> (u32, f32, f32) {
        let i = (a.floor() as u32).min(last);
        let edge = f64::from(i + 1);
        if b > edge {
            (i, (edge - a) as f32, (b - edge) as f32)
        } else {
            (i, (b - a) as f32, 0.0)
        }
    }

    fn row(&mut self, src: &[u8]) {
        let ((from_w, from_h), (to_w, to_h)) = (self.from, self.to);
        let sx = f64::from(to_w) / f64::from(from_w);
        self.across.fill(0.0);
        for (x, px) in (0..from_w).zip(src.as_chunks::<4>().0) {
            let (i, w0, w1) = Self::split(f64::from(x) * sx, f64::from(x + 1) * sx, to_w - 1);
            let o = i as usize * 4;
            for (c, v) in px.iter().enumerate() {
                let v = f32::from(*v);
                self.across[o + c] += v * w0;
                if w1 > 0.0 && i + 1 < to_w {
                    self.across[o + 4 + c] += v * w1;
                }
            }
        }
        let sy = f64::from(to_h) / f64::from(from_h);
        let (a, b) = (f64::from(self.taken) * sy, f64::from(self.taken + 1) * sy);
        self.taken += 1;
        let edge = f64::from(self.first + 1);
        let (w0, w1) = if b > edge {
            ((edge - a) as f32, (b - edge) as f32)
        } else {
            ((b - a) as f32, 0.0)
        };
        let [now, next] = &mut self.rows;
        for ((n, x), v) in now.iter_mut().zip(next.iter_mut()).zip(&self.across) {
            *n += v * w0;
            *x += v * w1;
        }
        if b >= edge - 1e-9 {
            self.emit();
        }
    }

    /// The target row made: out, and the next one begun.
    fn emit(&mut self) {
        if self.first < self.to.1 {
            self.out.extend(
                self.rows[0]
                    .iter()
                    .map(|v| v.round().clamp(0.0, 255.0) as u8),
            );
        }
        self.rows.swap(0, 1);
        self.rows[1].fill(0.0);
        self.first += 1;
    }

    fn finish(mut self) -> Level {
        while self.first < self.to.1 {
            self.emit();
        }
        Level {
            width: self.to.0,
            height: self.to.1,
            pixels: self.out,
        }
    }
}

/// An image a view wants: its key, and its size on the host, which says
/// what fetching and decoding it will take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Wanted {
    pub key: ImageKey,
    pub width: u32,
    pub height: u32,
}

/// The most a `width`×`height` image decoded to fit `long_side` takes,
/// mip levels included.
#[must_use]
pub fn decoded_bytes(width: u32, height: u32, long_side: u32) -> u64 {
    let (w, h) = fitted(width.max(1), height.max(1), long_side.max(1));
    u64::from(w) * u64::from(h) * 4 * 4 / 3 + 64
}

/// The size `width`×`height` takes to fit `long_side`, aspect kept.
fn fitted(width: u32, height: u32, long_side: u32) -> (u32, u32) {
    let long = width.max(height);
    if long <= long_side {
        return (width, height);
    }
    let scale = f64::from(long_side) / f64::from(long);
    let side = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
    (side(width), side(height))
}

/// 8-bit pixels of any colour type as premultiplied RGBA.
fn premultiplied(raw: &[u8], color: png::ColorType, line: usize, (w, h): (u32, u32)) -> Vec<u8> {
    let channels = match color {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        // Palettes are expanded by `normalize_to_color8`.
        png::ColorType::Rgba | png::ColorType::Indexed => 4,
    };
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for row in raw.chunks(line).take(h as usize) {
        for px in row.chunks_exact(channels).take(w as usize) {
            let [r, g, b, a] = match *px {
                [v] => [v, v, v, 255],
                [v, a] => [v, v, v, a],
                [r, g, b] => [r, g, b, 255],
                [r, g, b, a, ..] => [r, g, b, a],
                [] => [0; 4],
            };
            out.extend([mul(r, a), mul(g, a), mul(b, a), a]);
        }
    }
    out
}

fn mul(a: u8, b: u8) -> u8 {
    let t = u16::from(a) * u16::from(b) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

/// `level` and its halvings, down to a pixel.
fn mips(top: Level) -> Vec<Level> {
    let mut levels = vec![top];
    loop {
        let last = &levels[levels.len() - 1];
        if last.width == 1 && last.height == 1 {
            return levels;
        }
        let next = resample(last, (last.width / 2).max(1), (last.height / 2).max(1));
        levels.push(next);
    }
}

/// `src` at `w`×`h`, each pixel the average of the area it covers.
fn resample(src: &Level, w: u32, h: u32) -> Level {
    let across = pass(&src.pixels, (src.width, src.height), w, true);
    let pixels = pass(&across, (w, src.height), h, false);
    Level {
        width: w,
        height: h,
        pixels,
    }
}

/// One axis of [`resample`]: to `to` pixels across (or down).
fn pass(pixels: &[u8], (w, h): (u32, u32), to: u32, across: bool) -> Vec<u8> {
    let (from, lines) = if across { (w, h) } else { (h, w) };
    let (out_w, out_h) = if across { (to, h) } else { (w, to) };
    let at = |line: u32, i: u32| -> usize {
        let (x, y) = if across { (i, line) } else { (line, i) };
        (y as usize * w as usize + x as usize) * 4
    };
    let put = |line: u32, i: u32| -> usize {
        let (x, y) = if across { (i, line) } else { (line, i) };
        (y as usize * out_w as usize + x as usize) * 4
    };
    let mut out = vec![0; out_w as usize * out_h as usize * 4];
    let step = f64::from(from) / f64::from(to);
    for line in 0..lines {
        for i in 0..to {
            let (start, end) = (f64::from(i) * step, f64::from(i + 1) * step);
            let mut sum = [0.0f64; 4];
            let mut s = start.floor() as u32;
            while f64::from(s) < end && s < from {
                let weight = (f64::from(s + 1).min(end) - f64::from(s).max(start)).max(0.0);
                let p = at(line, s);
                for (c, v) in sum.iter_mut().enumerate() {
                    *v += f64::from(pixels[p + c]) * weight;
                }
                s += 1;
            }
            let o = put(line, i);
            for (c, v) in sum.iter().enumerate() {
                out[o + c] = (v / step).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

impl Level {
    /// The pixel at `(u, v)`, both 0..1 across the level, premultiplied:
    /// bilinear between texel centres, edges clamped, or the nearest
    /// texel. The GPU's sampler does the same sums.
    pub(crate) fn sample(&self, u: f32, v: f32, nearest: bool) -> [f32; 4] {
        let (w, h) = (self.width as f32, self.height as f32);
        let texel = |x: i64, y: i64| -> [f32; 4] {
            let x = x.clamp(0, i64::from(self.width) - 1) as usize;
            let y = y.clamp(0, i64::from(self.height) - 1) as usize;
            let p = (y * self.width as usize + x) * 4;
            let px = &self.pixels[p..p + 4];
            [
                f32::from(px[0]),
                f32::from(px[1]),
                f32::from(px[2]),
                f32::from(px[3]),
            ]
        };
        if nearest {
            return texel((u * w).floor() as i64, (v * h).floor() as i64);
        }
        let (x, y) = (u * w - 0.5, v * h - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let (a, b) = (texel(x0, y0), texel(x0 + 1, y0));
        let (c, d) = (texel(x0, y0 + 1), texel(x0 + 1, y0 + 1));
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            top + (bottom - top) * fy
        })
    }
}

/// Which window an image belongs to, on the grid: the screen, or a page
/// of history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    /// The grid row of its first row; negative above the grid.
    pub(crate) row: i64,
    pub(crate) rows: u32,
}

/// An image placed on the grid, cut to where it may be drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placed {
    pub(crate) key: ImageKey,
    pub(crate) layer: ImageLayer,
    /// x, y, width, height on the grid, in pixels.
    pub(crate) rect: [f32; 4],
    /// The part of the image in it: left, top, right, bottom, 0..1.
    pub(crate) uv: [f32; 4],
    /// Screen pixels per image pixel, across and down, before a pinch.
    pub(crate) scale: [f32; 2],
}

/// The size of the view's cells and grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cells {
    pub(crate) cell_w: u32,
    pub(crate) cell_h: u32,
    pub(crate) cols: u16,
    pub(crate) rows: u32,
    pub(crate) px: CellPx,
}

/// `draw`, of `window`, on the grid; `None` when nothing of it shows.
pub(crate) fn place(draw: &ImageDraw, window: Window, cells: Cells) -> Option<Placed> {
    if !draw.is_valid() || cells.px.width == 0 || cells.px.height == 0 {
        return None;
    }
    let sx = cells.cell_w as f32 / f32::from(cells.px.width);
    let sy = cells.cell_h as f32 / f32::from(cells.px.height);
    let top = window.row as f32 * cells.cell_h as f32;
    let rect = [
        draw.x as f32 * sx,
        top + draw.y as f32 * sy,
        draw.width as f32 * sx,
        draw.height as f32 * sy,
    ];
    // Cells it may cover: its own, within its window and the grid.
    let clip = draw.clip;
    let first = i64::from(clip.row).max(0) + window.row;
    let last =
        (i64::from(clip.row) + i64::from(clip.rows)).min(i64::from(window.rows)) + window.row;
    let (first, last) = (first.max(0), last.min(i64::from(cells.rows)));
    let (left, right) = (clip.col, clip.col.saturating_add(clip.cols).min(cells.cols));
    if first >= last || left >= right {
        return None;
    }
    let bounds = [
        f32::from(left) * cells.cell_w as f32,
        first as f32 * cells.cell_h as f32,
        f32::from(right) * cells.cell_w as f32,
        last as f32 * cells.cell_h as f32,
    ];
    let x0 = rect[0].max(bounds[0]);
    let y0 = rect[1].max(bounds[1]);
    let x1 = (rect[0] + rect[2]).min(bounds[2]);
    let y1 = (rect[1] + rect[3]).min(bounds[3]);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let s = draw.source;
    let (iw, ih) = (draw.image_width as f32, draw.image_height as f32);
    let u = |x: f32| (s.x as f32 + (x - rect[0]) / rect[2] * s.width as f32) / iw;
    let v = |y: f32| (s.y as f32 + (y - rect[1]) / rect[3] * s.height as f32) / ih;
    Some(Placed {
        key: draw.key,
        layer: draw.layer,
        rect: [x0, y0, x1 - x0, y1 - y0],
        uv: [u(x0), v(y0), u(x1), v(y1)],
        scale: [rect[2] / s.width as f32, rect[3] / s.height as f32],
    })
}

/// How `placed`, `pinch` times bigger, samples `bitmap`: the level, and
/// whether nearest. `image_width` is the image's size on the wire.
pub(crate) fn sampling(
    placed: &Placed,
    bitmap: &Bitmap,
    image_width: f32,
    pinch: f32,
) -> (usize, bool) {
    let shown = placed.scale[0].min(placed.scale[1]) * pinch;
    if shown > 2.0 {
        return (0, true);
    }
    // Texels of the first level per screen pixel.
    let texels = bitmap.levels[0].width as f32 / image_width / shown.max(f32::MIN_POSITIVE);
    let level = if texels > 1.0 {
        texels.log2().floor() as usize
    } else {
        0
    };
    (level.min(bitmap.levels.len() - 1), false)
}

/// How long an image may take before a block stands in for it.
pub(crate) const BLOCK_AFTER: Duration = Duration::from_millis(150);

/// What the renderer holds of an image it wants.
#[derive(Clone, Debug)]
enum Held {
    Waiting(Instant),
    Ready(Arc<Bitmap>),
    Failed,
}

/// An image to draw this frame.
#[derive(Clone, Debug)]
pub(crate) struct Shown {
    pub(crate) placed: Placed,
    /// The image's width on the wire, which texture coordinates count in.
    pub(crate) image_width: f32,
    pub(crate) look: Look,
}

#[derive(Clone, Debug)]
pub(crate) enum Look {
    Bitmap(Arc<Bitmap>),
    /// Still on its way.
    Block(Rgba),
}

impl PartialEq for Shown {
    fn eq(&self, other: &Self) -> bool {
        self.placed == other.placed
            && self.image_width.to_bits() == other.image_width.to_bits()
            && match (&self.look, &other.look) {
                (Look::Bitmap(a), Look::Bitmap(b)) => Arc::ptr_eq(a, b),
                (Look::Block(a), Look::Block(b)) => a == b,
                _ => false,
            }
    }
}

/// The images a renderer wants, and what it holds of each.
#[derive(Debug, Default)]
pub(crate) struct Shelf {
    held: HashMap<ImageKey, Held>,
    /// What its owner was last told it wants.
    told: Vec<Wanted>,
}

impl Shelf {
    /// Wants `keys` (in view first) and nothing else: what to tell, when
    /// that changed.
    pub(crate) fn want(&mut self, keys: Vec<Wanted>, now: Instant) -> Option<Vec<Wanted>> {
        let wanted: HashSet<ImageKey> = keys.iter().map(|w| w.key).collect();
        self.held.retain(|key, _| wanted.contains(key));
        for w in &keys {
            self.held.entry(w.key).or_insert(Held::Waiting(now));
        }
        (keys != self.told).then(|| {
            self.told.clone_from(&keys);
            keys
        })
    }

    /// `key` arrived: whether it is wanted.
    pub(crate) fn give(&mut self, key: ImageKey, bitmap: Arc<Bitmap>) -> bool {
        self.held
            .get_mut(&key)
            .map(|held| *held = Held::Ready(bitmap))
            .is_some()
    }

    /// `key` will not come: whether it was wanted.
    pub(crate) fn fail(&mut self, key: ImageKey) -> bool {
        self.held
            .get_mut(&key)
            .map(|held| *held = Held::Failed)
            .is_some()
    }

    /// What to draw of `placed`, and when to look again for blocks due.
    pub(crate) fn shown(
        &self,
        placed: Vec<(Placed, f32)>,
        block: Rgba,
        now: Instant,
    ) -> (Vec<Shown>, Option<Instant>) {
        let mut due: Option<Instant> = None;
        let shown = placed
            .into_iter()
            .filter_map(|(placed, image_width)| {
                let look = match self.held.get(&placed.key)? {
                    Held::Ready(bitmap) => Look::Bitmap(bitmap.clone()),
                    Held::Failed => return None,
                    Held::Waiting(since) => {
                        let at = *since + BLOCK_AFTER;
                        if at > now {
                            due = Some(due.map_or(at, |d| d.min(at)));
                            return None;
                        }
                        Look::Block(block)
                    }
                };
                Some(Shown {
                    placed,
                    image_width,
                    look,
                })
            })
            .collect();
        (shown, due)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use core_schema::term::{CellRect, ImageRect};

    pub(crate) fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(rgba).unwrap();
        out
    }

    /// `rgba`, `w`×`h`, as an interlaced (Adam7) PNG, each pass unfiltered.
    fn interlaced_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        const PASSES: [(u32, u32, u32, u32); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        let mut raw = Vec::new();
        for (x0, y0, dx, dy) in PASSES {
            if x0 >= w || y0 >= h {
                continue;
            }
            for y in (y0..h).step_by(dy as usize) {
                raw.push(0);
                for x in (x0..w).step_by(dx as usize) {
                    let p = ((y * w + x) * 4) as usize;
                    raw.extend_from_slice(&rgba[p..p + 4]);
                }
            }
        }
        let chunk = |out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut crc = crc32fast::Hasher::new();
            crc.update(kind);
            crc.update(data);
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&crc.finalize().to_be_bytes());
        };
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut header = Vec::new();
        header.extend_from_slice(&w.to_be_bytes());
        header.extend_from_slice(&h.to_be_bytes());
        header.extend_from_slice(&[8, 6, 0, 0, 1]);
        chunk(&mut out, b"IHDR", &header);
        chunk(&mut out, b"IDAT", &fdeflate::compress_to_vec(&raw));
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A `w`×`h` picture: red across, green down, alpha by both.
    fn gradient(w: u32, h: u32) -> Vec<u8> {
        (0..h)
            .flat_map(|y| {
                (0..w).flat_map(move |x| {
                    [
                        (x * 255 / w) as u8,
                        (y * 255 / h) as u8,
                        90,
                        (128 + (x + y) % 128) as u8,
                    ]
                })
            })
            .collect()
    }

    #[test]
    fn rows_streamed_shrink_as_a_whole_frame_would() {
        let (w, h) = (301, 157);
        let pixels = gradient(w, h);
        for long_side in [301, 120, 37, 1] {
            let streamed = decode(&png(w, h, &pixels), long_side).unwrap();
            let whole = decode(&interlaced_png(w, h, &pixels), long_side).unwrap();
            let (a, b) = (&streamed.levels[0], &whole.levels[0]);
            assert_eq!((a.width, a.height), (b.width, b.height), "{long_side}");
            assert!(a.width.max(a.height) <= long_side);
            let off = a
                .pixels
                .iter()
                .zip(&b.pixels)
                .map(|(x, y)| x.abs_diff(*y))
                .max()
                .unwrap();
            assert!(off <= 1, "{long_side}: off by {off}");
        }
        // Unshrunk, exactly the pixels, premultiplied.
        let same = decode(&png(w, h, &pixels), w).unwrap();
        let p = ((5 * w + 7) * 4) as usize;
        let [r, g, b, a] = [pixels[p], pixels[p + 1], pixels[p + 2], pixels[p + 3]];
        assert_eq!(
            same.levels[0].pixels[p..p + 4],
            [mul(r, a), mul(g, a), mul(b, a), a]
        );
    }

    #[test]
    fn past_the_shared_limits_nothing_is_decoded() {
        // Within the side limit, past the pixel one: refused from the header.
        let header_only = {
            let mut out = Vec::new();
            let e = png::Encoder::new(&mut out, 16_384, 1025);
            drop(e.write_header().unwrap());
            out
        };
        assert_eq!(
            decode(&header_only, 100),
            Err(BadImage::TooLarge {
                width: 16_384,
                height: 1025
            })
        );
    }

    pub(crate) fn draw(w: u32, h: u32) -> ImageDraw {
        ImageDraw {
            key: ImageKey([1; 32]),
            image_width: w,
            image_height: h,
            source: ImageRect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            },
            x: 0,
            y: 0,
            width: 20,
            height: 40,
            clip: CellRect {
                col: 0,
                row: 0,
                cols: 2,
                rows: 2,
            },
            layer: ImageLayer::AboveText,
        }
    }

    fn cells() -> Cells {
        Cells {
            cell_w: 8,
            cell_h: 16,
            cols: 10,
            rows: 5,
            px: CellPx {
                width: 10,
                height: 20,
            },
        }
    }

    #[test]
    fn a_png_is_premultiplied_and_halved_down_to_a_pixel() {
        let bitmap = decode(&png(2, 1, &[255, 0, 0, 255, 0, 0, 255, 128]), 100).unwrap();
        assert_eq!(bitmap.levels[0].pixels, [255, 0, 0, 255, 0, 0, 128, 128]);
        assert_eq!(bitmap.levels.len(), 2);
        assert_eq!(bitmap.levels[1].pixels, [128, 0, 64, 192]);
    }

    #[test]
    fn a_large_image_is_scaled_to_the_long_side_and_a_bomb_refused() {
        let bitmap = decode(&png(40, 10, &[200; 40 * 10 * 4]), 8).unwrap();
        assert_eq!((bitmap.levels[0].width, bitmap.levels[0].height), (8, 2));
        // 200 at alpha 200, premultiplied.
        assert!(
            bitmap.levels[0]
                .pixels
                .chunks(4)
                .all(|p| p == [157, 157, 157, 200])
        );
        // The header claims more than is allowed: nothing is allocated.
        let mut bomb = png(1, 1, &[0; 4]);
        bomb[16..20].copy_from_slice(&40_000u32.to_be_bytes());
        bomb[20..24].copy_from_slice(&40_000u32.to_be_bytes());
        assert!(matches!(
            decode(&bomb, 100),
            Err(BadImage::TooLarge { .. } | BadImage::Unreadable(_))
        ));
        assert!(matches!(
            decode(b"not a png", 100),
            Err(BadImage::Unreadable(_))
        ));
    }

    #[test]
    fn an_image_is_scaled_to_the_cells_and_cut_to_its_window() {
        let window = Window { row: 1, rows: 1 };
        let placed = place(&draw(4, 8), window, cells()).unwrap();
        // Two rows tall, but its window has one.
        assert_eq!(placed.rect, [0.0, 16.0, 16.0, 16.0]);
        assert_eq!(placed.uv, [0.0, 0.0, 1.0, 0.5]);
        assert_eq!(placed.scale, [4.0, 4.0]);
        // Above the grid: only what is on it.
        let placed = place(&draw(4, 8), Window { row: -1, rows: 2 }, cells()).unwrap();
        assert_eq!(placed.rect, [0.0, 0.0, 16.0, 16.0]);
        assert_eq!(placed.uv, [0.0, 0.5, 1.0, 1.0]);
        assert_eq!(
            place(&draw(4, 8), Window { row: -2, rows: 2 }, cells()),
            None
        );
    }

    #[test]
    fn a_wanted_image_shows_as_a_block_until_it_comes_and_not_once_it_failed() {
        let mut shelf = Shelf::default();
        let t0 = Instant::now();
        let (one, two) = (ImageKey([1; 32]), ImageKey([2; 32]));
        let want = |key| Wanted {
            key,
            width: 4,
            height: 4,
        };
        assert_eq!(
            shelf.want(vec![want(one), want(two)], t0),
            Some(vec![want(one), want(two)])
        );
        assert_eq!(shelf.want(vec![want(one), want(two)], t0), None);
        let placed = place(&draw(4, 8), Window { row: 0, rows: 2 }, cells()).unwrap();
        let other = Placed { key: two, ..placed };
        let block = Rgba([1, 2, 3, 4]);
        let at = |t| shelf.shown(vec![(placed, 4.0), (other, 4.0)], block, t);
        // Nothing at first, then blocks.
        let (shown, due) = at(t0);
        assert_eq!(shown, []);
        assert_eq!(due, Some(t0 + BLOCK_AFTER));
        let (shown, _) = at(t0 + BLOCK_AFTER);
        assert!(shown.iter().all(|s| matches!(s.look, Look::Block(_))));
        let bitmap = Arc::new(decode(&png(1, 1, &[0; 4]), 10).unwrap());
        assert!(shelf.give(one, bitmap));
        assert!(shelf.fail(two));
        let (shown, due) = shelf.shown(vec![(placed, 4.0), (other, 4.0)], block, t0);
        assert_eq!(shown.len(), 1);
        assert!(matches!(shown[0].look, Look::Bitmap(_)));
        assert_eq!(due, None);
        // No longer wanted: let go, and not taken.
        assert_eq!(shelf.want(vec![want(two)], t0), Some(vec![want(two)]));
        assert!(!shelf.give(one, Arc::new(decode(&png(1, 1, &[0; 4]), 10).unwrap())));
    }

    #[test]
    fn levels_are_picked_so_each_step_down_is_under_two() {
        let bitmap = decode(&png(64, 64, &[9; 64 * 64 * 4]), 1000).unwrap();
        let mut placed = place(&draw(64, 64), Window { row: 0, rows: 2 }, cells()).unwrap();
        // 64 texels onto 16 pixels: two halvings.
        assert_eq!(sampling(&placed, &bitmap, 64.0, 1.0), (2, false));
        assert_eq!(sampling(&placed, &bitmap, 64.0, 2.0), (1, false));
        placed.scale = [3.0, 3.0];
        assert_eq!(sampling(&placed, &bitmap, 64.0, 1.0), (0, true));
    }
}
