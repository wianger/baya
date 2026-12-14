//! Kitty graphics as Collie sends them (design §5): the render state's
//! image list made into one draw list per window, in host pixels.
//!
//! - Images are named by [`ImageKey`], hashed once per image generation
//!   (Ghostty never reuses one, so the generation alone names the pixels).
//! - A placement drawn over placeholder cells is placed whole, once, from
//!   where its runs sit in its grid, and each run is clipped from it: the
//!   runs of one image meet exactly, where each run's own rounded geometry
//!   would leave seams.
//! - The list is in painter's order (layer, z, image, placement, row,
//!   column), at most [`MAX_IMAGE_PLACEMENTS`] placements and
//!   [`MAX_IMAGE_RUNS`] runs of placeholder cells, the topmost kept.
//! - History's images are fingerprinted when the storage changes, and a
//!   new fingerprint moves `History::image_rev`.

use std::collections::{HashMap, HashSet, VecDeque};

use core_ports::{PixelFormat, TermPixels};
use core_schema::ids::ImageKey;
use core_schema::term::{
    CellPx, CellRect, ImageDraw, ImageLayer, ImageRect, MAX_IMAGE_PLACEMENTS, MAX_IMAGE_RUNS,
};
use libghostty_vt::Terminal;
use libghostty_vt::kitty::graphics::{ImageFormat, PlacementIterator};
use libghostty_vt::point::Space;
use libghostty_vt::render::{self, ImageIterator, Snapshot};

use crate::GHOSTTY;

/// The keys of images seen, by image generation, and the pixels of those
/// keyed since last taken.
#[derive(Debug)]
pub(crate) struct Keys {
    /// The size of a cell, in the pixels image geometry is in.
    cell: CellPx,
    by_generation: HashMap<u64, Keyed>,
    /// Whether pixels keyed are kept until taken.
    capture: bool,
    captured: VecDeque<(ImageKey, TermPixels)>,
    captured_bytes: usize,
}

#[derive(Clone, Copy, Debug)]
struct Keyed {
    key: ImageKey,
    id: u32,
    width: u32,
    height: u32,
}

/// The most pixels held captured and not yet taken: past it, the oldest
/// captures go (the image can still be read while the terminal has it).
const CAPTURED_BYTES: usize = 64 << 20;
/// The most captures held, however small: an image replaced over and over
/// is not kept over and over.
const CAPTURED_COUNT: usize = 256;

/// Generations remembered before those of images the terminal no longer
/// holds are forgotten. Those it still holds never are: a key in a draw
/// list must stay readable, history's included, which is not keyed again.
const KEYS_KEPT: usize = 4096;

impl Keys {
    pub(crate) fn new(capture: bool, cell: CellPx) -> Self {
        Self {
            cell,
            by_generation: HashMap::new(),
            capture,
            captured: VecDeque::new(),
            captured_bytes: 0,
        }
    }

    pub(crate) const fn cell(&self) -> CellPx {
        self.cell
    }

    /// The key of image `id` at `generation`, unless its pixels are not
    /// all there.
    fn of(&mut self, terminal: &Terminal<'static>, id: u32, generation: u64) -> Option<Keyed> {
        if let Some(keyed) = self.by_generation.get(&generation) {
            return Some(*keyed);
        }
        let graphics = terminal.kitty_graphics().expect(GHOSTTY);
        let image = graphics.image(id)?;
        if image.generation().expect(GHOSTTY) != generation {
            return None;
        }
        let pixels = pixels_of(&image)?;
        let mut hash = blake3::Hasher::new();
        hash.update(&pixels.width.to_le_bytes());
        hash.update(&pixels.height.to_le_bytes());
        hash.update(&[u8::try_from(pixels.format.channels()).expect("at most 4 channels")]);
        hash.update(&pixels.pixels);
        let keyed = Keyed {
            key: ImageKey(*hash.finalize().as_bytes()),
            id,
            width: pixels.width,
            height: pixels.height,
        };
        if self.by_generation.len() >= KEYS_KEPT {
            self.by_generation.retain(|generation, keyed| {
                graphics
                    .image(keyed.id)
                    .is_some_and(|i| i.generation().expect(GHOSTTY) == *generation)
            });
        }
        self.by_generation.insert(generation, keyed);
        if self.capture {
            self.captured_bytes += pixels.pixels.len();
            self.captured.push_back((keyed.key, pixels));
            while self.captured_bytes > CAPTURED_BYTES || self.captured.len() > CAPTURED_COUNT {
                let Some((_, gone)) = self.captured.pop_front() else {
                    break;
                };
                self.captured_bytes -= gone.pixels.len();
            }
        }
        Some(keyed)
    }

    /// The pixels keyed since last taken.
    pub(crate) fn take_captured(&mut self) -> Vec<(ImageKey, TermPixels)> {
        self.captured_bytes = 0;
        std::mem::take(&mut self.captured).into()
    }

    /// The pixels of `key`, if the terminal's shown screen still has an
    /// image that was keyed so.
    pub(crate) fn find(&self, terminal: &Terminal<'static>, key: ImageKey) -> Option<TermPixels> {
        let graphics = terminal.kitty_graphics().expect(GHOSTTY);
        self.by_generation
            .iter()
            .filter(|(_, keyed)| keyed.key == key)
            .find_map(|(generation, keyed)| {
                let image = graphics.image(keyed.id)?;
                (image.generation().expect(GHOSTTY) == *generation)
                    .then(|| pixels_of(&image))
                    .flatten()
            })
    }
}

/// An image's pixels, copied, unless they have not all arrived.
fn pixels_of(image: &libghostty_vt::kitty::graphics::Image<'_>) -> Option<TermPixels> {
    let format = match image.format().expect(GHOSTTY) {
        ImageFormat::Gray => PixelFormat::Gray,
        ImageFormat::GrayAlpha => PixelFormat::GrayAlpha,
        ImageFormat::Rgb => PixelFormat::Rgb,
        ImageFormat::Rgba => PixelFormat::Rgba,
        // Stored pixels are decoded; anything else is not drawn.
        _ => return None,
    };
    Some(TermPixels {
        width: image.width().expect(GHOSTTY),
        height: image.height().expect(GHOSTTY),
        format,
        pixels: image.data().expect(GHOSTTY)?.into(),
    })
}

/// A draw with what orders it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Ordered {
    order: (u8, i32, u32, u32, i32, u16),
    run: bool,
    draw: ImageDrawKey,
}

/// [`ImageDraw`] made orderable for deduplication.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ImageDrawKey(ImageDraw);

impl PartialOrd for ImageDrawKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ImageDrawKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let at = |d: &ImageDraw| {
            (
                d.key,
                (d.x, d.y, d.width, d.height),
                (d.source.x, d.source.y, d.source.width, d.source.height),
                (d.clip.col, d.clip.row, d.clip.cols, d.clip.rows),
            )
        };
        at(&self.0).cmp(&at(&other.0))
    }
}

/// Adds what the snapshot's images draw to `out`, a viewport row `r`
/// being window row `r + shift`.
///
/// A window read in several viewports (a page of history) passes the
/// placements earlier viewports drew in `drawn`, which this one adds to:
/// a placement is taken from the first viewport that draws it. A direct
/// placement is where it is in each, but a child placed relative to a
/// virtual parent is anchored to the parent's first cells in the viewport,
/// which in a later viewport are a continuation, so it would come again.
pub(crate) fn read(
    snapshot: &Snapshot<'static, '_>,
    iterator: &mut ImageIterator<'static>,
    terminal: &Terminal<'static>,
    keys: &mut Keys,
    (shift, drawn): (i32, &mut HashSet<(u32, u32)>),
    out: &mut Vec<Ordered>,
) {
    let earlier = drawn.clone();
    let cell = keys.cell;
    let (cw, ch) = (u32::from(cell.width), u32::from(cell.height));
    let mut entries = iterator.update(snapshot).expect(GHOSTTY);
    while let Some(entry) = entries.next() {
        if entry.protocol().expect(GHOSTTY) != render::ImageProtocol::Kitty {
            continue;
        }
        let id = entry.image_id().expect(GHOSTTY);
        let placement = entry.kitty_placement_id().expect(GHOSTTY).unwrap_or(0);
        let virtual_run = entry.kitty_virtual().expect(GHOSTTY);
        // Runs are a placement's rows, each drawn apart; an unnamed
        // placement cannot be told from another of its image.
        if virtual_run.is_none() && placement != 0 {
            if earlier.contains(&(id, placement)) {
                continue;
            }
            drawn.insert((id, placement));
        }
        let Some(keyed) = keys.of(terminal, id, entry.image_generation().expect(GHOSTTY)) else {
            continue;
        };
        let col = entry.viewport_col().expect(GHOSTTY);
        let row = entry.viewport_row().expect(GHOSTTY).saturating_add(shift);
        let cols = entry.grid_cols().expect(GHOSTTY);
        let rows = entry.grid_rows().expect(GHOSTTY);
        let Some((x, y, width, height, source)) = (match virtual_run {
            Some(run) => whole_placement(run, keyed, (col, row), (cw, ch)),
            None => Some((
                i64::from(col) * i64::from(cw) + i64::from(entry.cell_offset_x().expect(GHOSTTY)),
                i64::from(row) * i64::from(ch) + i64::from(entry.cell_offset_y().expect(GHOSTTY)),
                u64::from(entry.pixel_width().expect(GHOSTTY)),
                u64::from(entry.pixel_height().expect(GHOSTTY)),
                ImageRect {
                    x: entry.source_x().expect(GHOSTTY),
                    y: entry.source_y().expect(GHOSTTY),
                    width: entry.source_width().expect(GHOSTTY),
                    height: entry.source_height().expect(GHOSTTY),
                },
            )),
        }) else {
            continue;
        };
        // Columns left of the window are cut from the clip, not the image.
        let first = col.max(0);
        let last = col.saturating_add(i32::try_from(cols).unwrap_or(i32::MAX));
        let (Ok(x), Ok(y), Ok(width), Ok(height), Ok(clip_col), Ok(clip_cols), Ok(clip_rows)) = (
            i32::try_from(x),
            i32::try_from(y),
            u32::try_from(width),
            u32::try_from(height),
            u16::try_from(first),
            u16::try_from(last - first),
            u16::try_from(rows),
        ) else {
            continue;
        };
        let draw = ImageDraw {
            key: keyed.key,
            image_width: keyed.width,
            image_height: keyed.height,
            source,
            x,
            y,
            width,
            height,
            clip: CellRect {
                col: clip_col,
                row,
                cols: clip_cols,
                rows: clip_rows,
            },
            layer: match entry.layer().expect(GHOSTTY) {
                render::ImageLayer::BelowBackground => ImageLayer::BelowBackground,
                render::ImageLayer::BelowText => ImageLayer::BelowText,
                render::ImageLayer::AboveText => ImageLayer::AboveText,
            },
        };
        if !draw.is_valid() {
            continue;
        }
        let layer = match draw.layer {
            ImageLayer::BelowBackground => 0,
            ImageLayer::BelowText => 1,
            ImageLayer::AboveText => 2,
        };
        out.push(Ordered {
            order: (
                layer,
                entry.z().expect(GHOSTTY),
                id,
                placement,
                row,
                clip_col,
            ),
            run: virtual_run.is_some(),
            draw: ImageDrawKey(draw),
        });
    }
}

/// Where the whole virtual placement of a run at window cell (`col`,
/// `row`) is drawn, fitted in its grid as Ghostty fits a direct one (patch
/// 0002): centred, keeping its aspect. `None` for an empty grid or image.
fn whole_placement(
    run: render::VirtualRun,
    keyed: Keyed,
    (col, row): (i32, i32),
    (cw, ch): (u32, u32),
) -> Option<(i64, i64, u64, u64, ImageRect)> {
    let (bw, bh) = (
        u64::from(run.columns) * u64::from(cw),
        u64::from(run.rows) * u64::from(ch),
    );
    let (iw, ih) = (u64::from(keyed.width), u64::from(keyed.height));
    if bw == 0 || bh == 0 || iw == 0 || ih == 0 {
        return None;
    }
    let (w, h) = if iw * bh > bw * ih {
        (bw, (bw * ih / iw).max(1))
    } else {
        ((bh * iw / ih).max(1), bh)
    };
    let left = i64::from(col) - i64::from(run.col);
    let top = i64::from(row) - i64::from(run.row);
    Some((
        left * i64::from(cw) + i64::try_from((bw - w) / 2).ok()?,
        top * i64::from(ch) + i64::try_from((bh - h) / 2).ok()?,
        w,
        h,
        ImageRect {
            x: 0,
            y: 0,
            width: keyed.width,
            height: keyed.height,
        },
    ))
}

/// The draw list of a window of `rows` rows: what reaches it, in painter's
/// order, once each, the topmost kept within the bounds.
pub(crate) fn finish(mut all: Vec<Ordered>, rows: usize) -> Vec<ImageDraw> {
    let rows = i64::try_from(rows).unwrap_or(i64::MAX);
    all.retain(|o| {
        let clip = o.draw.0.clip;
        i64::from(clip.row) < rows && i64::from(clip.row) + i64::from(clip.rows) > 0
    });
    all.sort();
    all.dedup();
    let (mut placements, mut runs) = (0, 0);
    let mut kept: Vec<ImageDraw> = all
        .into_iter()
        .rev()
        .filter(|o| {
            let count = if o.run { &mut runs } else { &mut placements };
            *count += 1;
            *count
                <= if o.run {
                    MAX_IMAGE_RUNS
                } else {
                    MAX_IMAGE_PLACEMENTS
                }
        })
        .map(|o| o.draw.0)
        .collect();
    kept.reverse();
    kept
}

/// What decides the images drawn in history: every placement that starts
/// there (at its row's number, `pruned` rows having gone before history's
/// first), and every one placed by placeholder cells (which may be there).
/// Where a placement placed relative to another is cannot be read (Ghostty
/// tells neither its parent nor its offsets), so while one is there, any
/// change to the images counts.
pub(crate) fn history_fingerprint(
    terminal: &Terminal<'static>,
    placements: &mut PlacementIterator<'static>,
    pruned: u64,
) -> [u8; 32] {
    let graphics = terminal.kitty_graphics().expect(GHOSTTY);
    let mut seen: Vec<[u64; 16]> = Vec::new();
    let mut relative = false;
    let mut iteration = placements.update(&graphics).expect(GHOSTTY);
    while let Some(p) = iteration.next() {
        let id = p.image_id().expect(GHOSTTY);
        let Some(image) = graphics.image(id) else {
            continue;
        };
        let at = if let Some(rect) = p.rect(&image).expect(GHOSTTY) {
            match terminal
                .point_from_grid_ref(rect.start(), Space::History)
                .expect(GHOSTTY)
            {
                Some(at) => [u64::from(at.x), pruned + u64::from(at.y)],
                // On the screen: not in history.
                None => continue,
            }
        } else {
            // Neither on the grid nor virtual: placed relative to another.
            relative |= !p.is_virtual().expect(GHOSTTY);
            [u64::MAX; 2]
        };
        seen.push([
            u64::from(id),
            u64::from(p.placement_id().expect(GHOSTTY)),
            image.generation().expect(GHOSTTY),
            u64::from(p.is_virtual().expect(GHOSTTY)),
            at[0],
            at[1],
            u64::from(p.columns().expect(GHOSTTY)),
            u64::from(p.rows().expect(GHOSTTY)),
            u64::from(p.x_offset().expect(GHOSTTY)),
            u64::from(p.y_offset().expect(GHOSTTY)),
            u64::from(p.source_x().expect(GHOSTTY)),
            u64::from(p.source_y().expect(GHOSTTY)),
            u64::from(p.source_width().expect(GHOSTTY)),
            u64::from(p.source_height().expect(GHOSTTY)),
            u64::from(p.z().expect(GHOSTTY).cast_unsigned()),
            0,
        ]);
    }
    seen.sort_unstable();
    let mut hash = blake3::Hasher::new();
    if relative {
        hash.update(&graphics.generation().expect(GHOSTTY).to_le_bytes());
    }
    for one in &seen {
        for value in one {
            hash.update(&value.to_le_bytes());
        }
    }
    *hash.finalize().as_bytes()
}
