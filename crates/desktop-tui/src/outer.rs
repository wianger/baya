//! Terminal images on the terminal the desktop runs in (design §10).
//!
//! - The terminal is asked once, before any key is read, whether it takes
//!   Kitty graphics and what it is ([`PROBE`], [`probed`]). Only Kitty and
//!   Ghostty draw images over placeholder cells, which is what a pane
//!   needs: the image moves and is cut with its cells, and never covers
//!   the desktop's own text.
//! - There, each part of an image drawn goes once (cut out here, PNG,
//!   encoded off the loop, quiet) under a 24-bit ID: a virtual placement
//!   shows its image whole, whatever part it names. Each size drawn is a
//!   placement of its own; its cells are placeholders, the image's ID in
//!   their colour, the placement's in their underline colour, row and
//!   column in two diacritics. Only cells the program left blank take
//!   them.
//! - Elsewhere, an image is a dim `[img 800×600]` on its blank cells, in a
//!   box when it has room.
//! - Every shown terminal's images show, under one budget: the parts
//!   drawn, the focused terminal's first, each screen's top to bottom,
//!   left to right, as many as fit in [`SENT_COUNT`] and [`SENT_BYTES`];
//!   the same parts for the same screens, never let go of while shown.
//!   The rest are labels.
//! - A part's pixels are read and encoded [`JOBS_AT_ONCE`] at a time, none
//!   while [`QUEUED_BYTES`] wait to be sent; a frame sends up to
//!   [`FRAME_BYTES`]. A part is checked to be still wanted (its terminal
//!   shown through the same attachment, drawing the same part) as it is
//!   queued and as it is sent; it shows once sent.
//! - An image no shown screen has drawn for [`KEEP`] is deleted from the
//!   terminal, on a wake of its own; one a still screen draws never is.
//!   Past [`SENT_BYTES`] or [`SENT_COUNT`] the longest undrawn goes. Every
//!   image sent is deleted when the desktop ends, even in a panic.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use core_ports::{PixelFormat, TermPixels};
use core_schema::bulk::image_fits;
use core_schema::ids::{ImageKey, TermId};
use core_schema::term::{CellPx, CellRect, ImageDraw, ImageRect, Row, TermSnapshot};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

/// What the terminal is asked: a Kitty graphics query, its name and
/// version (XTVERSION), its Kitty keyboard flags, then its attributes
/// (DA1), which every terminal answers, last. One round trip for all.
pub const PROBE: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[>0q\x1b[?u\x1b[c";

/// How long the answers are waited for.
pub const PROBE_WAIT: Duration = Duration::from_millis(200);

/// How long an image no longer drawn stays in the terminal.
pub const KEEP: Duration = Duration::from_secs(10);
/// The most PNG bytes kept in the terminal.
pub const SENT_BYTES: usize = 64 << 20;
/// The most images kept in the terminal.
pub const SENT_COUNT: usize = 64;

/// An image as the outer terminal has it: a key, and the part of it.
pub type Part = (ImageKey, ImageRect);

fn part_of(draw: &ImageDraw) -> Part {
    (draw.key, draw.source)
}

fn rect_key(r: ImageRect) -> [u32; 4] {
    [r.x, r.y, r.width, r.height]
}

/// How images show on the terminal the desktop runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outer {
    /// Kitty graphics, drawn over placeholder cells.
    Kitty,
    /// A label where an image would be.
    Text,
}

/// What the terminal said to [`PROBE`], and what was typed meanwhile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probed {
    pub outer: Outer,
    /// It reports Kitty keyboard flags, so it can tell keys apart.
    pub kitty_keys: bool,
    /// The bytes that answered nothing: keys typed while it was asked, in
    /// the order typed.
    pub typed: Vec<u8>,
}

/// One piece of what came back: an answer, or bytes typed.
enum Piece<'a> {
    Reply(&'a [u8]),
    Typed(u8),
    /// An answer begun but not finished.
    Partial,
}

/// The piece at the start of `bytes`.
fn piece(bytes: &[u8]) -> Piece<'_> {
    match bytes {
        // APC (graphics) and DCS (XTVERSION), up to ST.
        [0x1b, b'_' | b'P', rest @ ..] => match rest.windows(2).position(|w| w == b"\x1b\\") {
            Some(at) => Piece::Reply(&bytes[..at + 4]),
            None => Piece::Partial,
        },
        // `CSI ? params u` (keyboard flags) and `CSI ? params c` (DA1).
        [0x1b, b'[', b'?', rest @ ..] => {
            match rest
                .iter()
                .position(|b| !(b.is_ascii_digit() || *b == b';'))
            {
                Some(at) if matches!(rest[at], b'u' | b'c') => Piece::Reply(&bytes[..at + 4]),
                Some(_) => Piece::Typed(bytes[0]),
                None => Piece::Partial,
            }
        }
        [first, ..] if bytes != b"\x1b" && bytes != b"\x1b[" => Piece::Typed(*first),
        _ => Piece::Partial,
    }
}

/// What `bytes`, all that came back so far, say: `None` until DA1's
/// answer is in, unless `done` (the wait is over), when what is unfinished
/// counts as typed.
#[must_use]
pub fn probed(bytes: &[u8], done: bool) -> Option<Probed> {
    let mut replies: Vec<&[u8]> = Vec::new();
    let mut typed = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match piece(&bytes[at..]) {
            Piece::Reply(reply) => {
                at += reply.len();
                replies.push(reply);
            }
            Piece::Typed(byte) => {
                typed.push(byte);
                at += 1;
            }
            Piece::Partial if done => {
                typed.extend_from_slice(&bytes[at..]);
                break;
            }
            Piece::Partial => return None,
        }
    }
    let answered = replies
        .iter()
        .any(|r| r.starts_with(b"\x1b[?") && r.ends_with(b"c"));
    if !answered && !done {
        return None;
    }
    let graphics = replies.iter().any(|r| r.starts_with(b"\x1b_Gi=31;OK"));
    let name = replies
        .iter()
        .find_map(|r| r.strip_prefix(b"\x1bP>|"))
        .map_or_else(String::new, |r| {
            String::from_utf8_lossy(r).to_ascii_lowercase()
        });
    let placeholders = name.starts_with("kitty") || name.starts_with("ghostty");
    let kitty_keys = replies
        .iter()
        .any(|r| r.starts_with(b"\x1b[?") && r.ends_with(b"u"));
    Some(Probed {
        outer: if graphics && placeholders {
            Outer::Kitty
        } else {
            Outer::Text
        },
        kitty_keys,
        typed,
    })
}

/// Where an image's cells go, in the screen's cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageCells {
    /// Placeholders of placement `placement` of image `id`, whose top left
    /// cell is at `col`, `row`.
    Placeholder {
        id: u32,
        placement: u32,
        col: i32,
        row: i32,
        clip: CellRect,
    },
    Label {
        clip: CellRect,
        width: u32,
        height: u32,
    },
}

/// The IDs of the images in the terminal now, for the end.
static SENT: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

/// What deletes every image sent: for the end, panics included (it never
/// waits on a lock a panic may hold).
#[must_use]
pub fn delete_all() -> Vec<u8> {
    let Ok(mut sent) = SENT.try_lock() else {
        return Vec::new();
    };
    let ids = std::mem::take(&mut *sent);
    ids.into_iter().flat_map(delete).collect()
}

fn delete(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").into_bytes()
}

/// A part of an image as one shown terminal's attachment draws it: its
/// terminal, attachment, image key and crop.
type Which = (TermId, u64, ImageKey, [u32; 4]);

/// A part to read the pixels of and encode, for [`Images::encoded`].
pub type Job = (TermId, u64, Part);

/// One shown terminal's screen, as [`Images::plan`] takes it.
#[derive(Clone, Copy, Debug)]
pub struct OnScreen<'a> {
    pub term: TermId,
    pub attach: u64,
    pub images: &'a [ImageDraw],
    pub cell_px: CellPx,
}

/// The most parts whose pixels are read and encoded at once: more wait,
/// as labels, for a turn.
pub const JOBS_AT_ONCE: usize = 2;
/// The most PNG bytes encoded and waiting to be sent: past it no job is
/// started.
pub const QUEUED_BYTES: usize = 16 << 20;
/// The most PNG bytes one frame sends (one image at least): the rest go
/// with the next frames, so keys and screens never wait long behind them.
pub const FRAME_BYTES: usize = 2 << 20;

struct Sent {
    id: u32,
    bytes: usize,
    /// Since when no shown screen draws it; `None` while one does.
    unreferenced: Option<Instant>,
}

/// An image encoded, waiting for a frame to send it.
struct Queued {
    which: Which,
    id: u32,
    png_bytes: usize,
    out: Vec<u8>,
}

/// The images of every shown terminal on the outer one, under one budget.
pub struct Images {
    outer: Outer,
    /// In the terminal: only these are placed.
    sent: HashMap<Which, Sent>,
    sent_bytes: usize,
    /// Encoded, to send.
    queued: std::collections::VecDeque<Queued>,
    queued_bytes: usize,
    /// Being read and encoded.
    jobs: HashSet<Which>,
    /// Too large, or not to be read: shown as labels.
    refused: HashSet<(TermId, u64, ImageKey)>,
    placements: HashMap<(Which, u16, u16), u32>,
    /// The parts the last plan shows.
    shown: HashSet<Which>,
    /// Sent since the last plan: it places them.
    landed: bool,
    next_id: u32,
    next_placement: u32,
    out: Vec<u8>,
}

impl std::fmt::Debug for Images {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Images")
            .field("outer", &self.outer)
            .field("sent", &self.sent.len())
            .field("queued", &self.queued.len())
            .field("jobs", &self.jobs.len())
            .finish_non_exhaustive()
    }
}

impl Images {
    #[must_use]
    pub fn new(outer: Outer) -> Self {
        Self {
            outer,
            sent: HashMap::new(),
            sent_bytes: 0,
            queued: std::collections::VecDeque::new(),
            queued_bytes: 0,
            jobs: HashSet::new(),
            refused: HashSet::new(),
            placements: HashMap::new(),
            shown: HashSet::new(),
            landed: false,
            next_id: 0,
            next_placement: 0,
            out: Vec::new(),
        }
    }

    /// The cells of each of `screens`' images, the first screens' first,
    /// and the parts to read and encode for [`Images::encoded`]: no more
    /// than [`JOBS_AT_ONCE`] at once, none while [`QUEUED_BYTES`] wait.
    /// A part shows once it is sent, its cells left as they are until
    /// then; one not to be shown is a label.
    pub fn plan(
        &mut self,
        screens: &[OnScreen<'_>],
        now: Instant,
    ) -> (Vec<(TermId, Vec<ImageCells>)>, Vec<Job>) {
        self.landed = false;
        self.shown = self.to_show(screens);
        let mut planned = Vec::new();
        let mut jobs = Vec::new();
        for screen in screens {
            let mut cells = Vec::new();
            for draw in screen.images.iter().filter(|d| d.is_valid()) {
                let label = ImageCells::Label {
                    clip: draw.clip,
                    width: draw.image_width,
                    height: draw.image_height,
                };
                let (key, rect) = part_of(draw);
                let which = (screen.term, screen.attach, key, rect_key(rect));
                if !self.shown.contains(&which) {
                    cells.push(label);
                    continue;
                }
                // Wanted and not yet sent: nothing drawn meanwhile, so
                // that no label flashes before it.
                let Some(sent) = self.sent.get(&which) else {
                    if self.jobs.len() < JOBS_AT_ONCE
                        && self.queued_bytes < QUEUED_BYTES
                        && !self.queued.iter().any(|q| q.which == which)
                        && self.jobs.insert(which)
                    {
                        jobs.push((screen.term, screen.attach, (key, rect)));
                    }
                    continue;
                };
                let id = sent.id;
                match self.placement(which, draw, id, screen.cell_px) {
                    Some((placement, col, row)) => cells.push(ImageCells::Placeholder {
                        id,
                        placement,
                        col,
                        row,
                        clip: draw.clip,
                    }),
                    None => cells.push(label),
                }
            }
            planned.push((screen.term, cells));
        }
        // Referenced while shown; the clock of the rest starts now.
        for (which, sent) in &mut self.sent {
            if self.shown.contains(which) {
                sent.unreferenced = None;
            } else {
                sent.unreferenced.get_or_insert(now);
            }
        }
        // Waiting to be sent and no longer wanted: never sent.
        self.drop_unwanted_queue();
        self.expire(now);
        self.trim(None);
        (planned, jobs)
    }

    /// The parts of `screens` to show: theirs in order, each top to bottom,
    /// left to right, while the terminal keeps them all.
    fn to_show(&self, screens: &[OnScreen<'_>]) -> HashSet<Which> {
        let mut shown = HashSet::new();
        if self.outer == Outer::Text {
            return shown;
        }
        let mut bytes = 0;
        for screen in screens {
            let mut order: Vec<&ImageDraw> = screen
                .images
                .iter()
                .filter(|d| {
                    d.is_valid() && !self.refused.contains(&(screen.term, screen.attach, d.key))
                })
                .collect();
            order.sort_by_key(|d| (d.clip.row, d.clip.col));
            for draw in order {
                let (key, rect) = part_of(draw);
                let which = (screen.term, screen.attach, key, rect_key(rect));
                if shown.contains(&which) {
                    continue;
                }
                if shown.len() == SENT_COUNT || bytes > SENT_BYTES {
                    return shown;
                }
                shown.insert(which);
                bytes += self.sent.get(&which).map_or(0, |s| s.bytes);
            }
        }
        shown
    }

    /// The placement of `draw`'s size and part, made if new; and its top
    /// left cell. `None` past what placeholders can address.
    fn placement(
        &mut self,
        which: Which,
        draw: &ImageDraw,
        id: u32,
        px: CellPx,
    ) -> Option<(u32, i32, i32)> {
        let (cw, ch) = (i64::from(px.width.max(1)), i64::from(px.height.max(1)));
        let (x, y) = (i64::from(draw.x), i64::from(draw.y));
        let col = x.div_euclid(cw);
        let row = y.div_euclid(ch);
        let cols = (x + i64::from(draw.width) + cw - 1).div_euclid(cw) - col;
        let rows = (y + i64::from(draw.height) + ch - 1).div_euclid(ch) - row;
        let most = i64::try_from(DIACRITICS.len()).unwrap_or(0);
        if cols > most || rows > most {
            return None;
        }
        let (cols, rows) = (u16::try_from(cols).ok()?, u16::try_from(rows).ok()?);
        let placement = if let Some(p) = self.placements.get(&(which, cols, rows)) {
            *p
        } else {
            self.next_placement = next_id(self.next_placement);
            let p = self.next_placement;
            self.placements.insert((which, cols, rows), p);
            self.out.extend(
                format!("\x1b_Ga=p,U=1,i={id},p={p},c={cols},r={rows},q=2\x1b\\").into_bytes(),
            );
            p
        };
        Some((
            placement,
            i32::try_from(col).ok()?,
            i32::try_from(row).ok()?,
        ))
    }

    /// `job`'s part encoded as `png`, or `None` when it will not be:
    /// queued to send, if it is still wanted (its terminal shown through
    /// the same attachment, drawing the same part).
    pub fn encoded(&mut self, (term, attach, (key, rect)): Job, png: Option<&[u8]>) {
        let which = (term, attach, key, rect_key(rect));
        if !self.jobs.remove(&which) {
            return;
        }
        let Some(png) = png else {
            self.refused.insert((term, attach, key));
            return;
        };
        if !self.shown.contains(&which) {
            return;
        }
        self.next_id = next_id(self.next_id);
        let id = self.next_id;
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        let chunks: Vec<&[u8]> = data.as_bytes().chunks(4096).collect();
        let mut out = Vec::with_capacity(data.len() + chunks.len() * 32);
        for (i, chunk) in chunks.iter().enumerate() {
            let more = u8::from(i + 1 < chunks.len());
            let keys = if i == 0 {
                format!("a=t,f=100,t=d,i={id},q=2,m={more}")
            } else {
                format!("q=2,m={more}")
            };
            out.extend(format!("\x1b_G{keys};").into_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\x1b\\");
        }
        self.queued_bytes += png.len();
        self.queued.push_back(Queued {
            which,
            id,
            png_bytes: png.len(),
            out,
        });
    }

    /// Sends what waits, up to [`FRAME_BYTES`] (one image at least), each
    /// only if it is still wanted; true when any was sent, to be placed
    /// by the next plan.
    pub fn flush(&mut self) -> bool {
        self.drop_unwanted_queue();
        let mut budget = FRAME_BYTES;
        let mut sent_any = false;
        while let Some(queued) = self.queued.pop_front() {
            if sent_any && queued.out.len() > budget {
                self.queued.push_front(queued);
                break;
            }
            self.queued_bytes -= queued.png_bytes;
            budget = budget.saturating_sub(queued.out.len());
            self.out.extend(queued.out);
            SENT.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(queued.id);
            self.sent.insert(
                queued.which,
                Sent {
                    id: queued.id,
                    bytes: queued.png_bytes,
                    unreferenced: None,
                },
            );
            self.sent_bytes += queued.png_bytes;
            self.trim(Some(queued.which));
            sent_any = true;
        }
        self.landed |= sent_any;
        sent_any
    }

    /// Whether images were sent that no plan has placed yet.
    #[must_use]
    pub const fn landed(&self) -> bool {
        self.landed
    }

    /// Whether more waits to be sent: another frame is wanted.
    #[must_use]
    pub fn waiting(&self) -> bool {
        !self.queued.is_empty()
    }

    fn drop_unwanted_queue(&mut self) {
        let shown = &self.shown;
        let mut freed = 0;
        self.queued.retain(|q| {
            let keep = shown.contains(&q.which);
            if !keep {
                freed += q.png_bytes;
            }
            keep
        });
        self.queued_bytes -= freed;
    }

    /// When the next image no shown screen draws is due to go.
    #[must_use]
    pub fn due(&self) -> Option<Instant> {
        self.sent
            .values()
            .filter_map(|s| s.unreferenced)
            .min()
            .map(|since| since + KEEP)
    }

    /// Deletes what no shown screen has drawn for [`KEEP`]; an image a
    /// screen still draws never goes, however long it stays still.
    pub fn expire(&mut self, now: Instant) {
        let old: Vec<Which> = self
            .sent
            .iter()
            .filter(|(_, s)| {
                s.unreferenced
                    .is_some_and(|t| now.duration_since(t) >= KEEP)
            })
            .map(|(w, _)| *w)
            .collect();
        for which in old {
            self.drop_image(which);
        }
    }

    /// Lets the longest unreferenced go while past [`SENT_BYTES`] or
    /// [`SENT_COUNT`], sparing what is shown and `fresh`.
    fn trim(&mut self, fresh: Option<Which>) {
        while self.sent_bytes > SENT_BYTES || self.sent.len() > SENT_COUNT {
            let oldest = self
                .sent
                .iter()
                .filter(|(w, _)| Some(**w) != fresh && !self.shown.contains(*w))
                // Unreferenced longest first; one just sent, not yet
                // planned, last.
                .min_by_key(|(_, s)| (s.unreferenced.is_none(), s.unreferenced))
                .map(|(w, _)| *w);
            let Some(oldest) = oldest else {
                return;
            };
            self.drop_image(oldest);
        }
    }

    fn drop_image(&mut self, which: Which) {
        if let Some(sent) = self.sent.remove(&which) {
            self.sent_bytes -= sent.bytes;
            self.out.extend(delete(sent.id));
            SENT.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&sent.id);
        }
        self.placements.retain(|(w, ..), _| *w != which);
    }

    /// What to write to the terminal before the next frame.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
}

/// The next 24-bit ID after `id`, never 0: colours carry them.
fn next_id(id: u32) -> u32 {
    if id >= 0x00FF_FFFF { 1 } else { id + 1 }
}

/// The part `rect` of `pixels`, as a PNG, quickly; `None` when it is too
/// large to send or not in the image.
#[must_use]
pub fn encode(pixels: &TermPixels, rect: ImageRect) -> Option<Vec<u8>> {
    if !image_fits(pixels.width, pixels.height) {
        return None;
    }
    let whole =
        rect.x == 0 && rect.y == 0 && rect.width == pixels.width && rect.height == pixels.height;
    let cut;
    let pixels = if whole {
        pixels
    } else {
        cut = crop(pixels, rect)?;
        &cut
    };
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, pixels.width, pixels.height);
    encoder.set_color(match pixels.format {
        PixelFormat::Gray => png::ColorType::Grayscale,
        PixelFormat::GrayAlpha => png::ColorType::GrayscaleAlpha,
        PixelFormat::Rgb => png::ColorType::Rgb,
        PixelFormat::Rgba => png::ColorType::Rgba,
    });
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&pixels.pixels).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// The part `rect` of `pixels`, cut to the image; `None` if none of it is.
fn crop(pixels: &TermPixels, rect: ImageRect) -> Option<TermPixels> {
    let right = rect.x.checked_add(rect.width)?.min(pixels.width);
    let bottom = rect.y.checked_add(rect.height)?.min(pixels.height);
    if rect.x >= right || rect.y >= bottom {
        return None;
    }
    let channels = pixels.format.channels();
    let line = pixels.width as usize * channels;
    let (from, to) = (rect.x as usize * channels, right as usize * channels);
    let mut out = Vec::with_capacity((to - from) * (bottom - rect.y) as usize);
    for y in rect.y..bottom {
        let start = y as usize * line;
        out.extend_from_slice(pixels.pixels.get(start + from..start + to)?);
    }
    Some(TermPixels {
        width: right - rect.x,
        height: bottom - rect.y,
        format: pixels.format,
        pixels: out.into(),
    })
}

/// Whether the cell at `col` of `row` holds nothing the program drew.
fn blank(row: &Row, col: u16) -> bool {
    let mut at = 0u16;
    for run in &row.runs {
        let width = u16::try_from(run.cell.width.columns()).unwrap_or(1);
        let span = run.count.saturating_mul(width);
        if col < at.saturating_add(span) {
            return matches!(run.cell.grapheme.as_str(), "" | " ");
        }
        at = at.saturating_add(span);
    }
    true
}

/// The cells of `clip` within `screen` and `area`, each with its place in
/// the area.
fn cells_of(
    clip: CellRect,
    screen: &TermSnapshot,
    area: Rect,
) -> impl Iterator<Item = (u16, u16, (u16, u16))> + '_ {
    let rows = i64::from(screen.rows.min(area.height));
    let cols = screen.cols.min(area.width);
    let first = i64::from(clip.row).max(0);
    let last = (i64::from(clip.row) + i64::from(clip.rows)).min(rows);
    (first..last.max(first)).flat_map(move |row| {
        let row = u16::try_from(row).unwrap_or(u16::MAX);
        (clip.col..clip.col.saturating_add(clip.cols).min(cols))
            .filter(move |col| {
                screen
                    .lines
                    .get(usize::from(row))
                    .is_none_or(|r| blank(r, *col))
            })
            .map(move |col| (col, row, (area.x + col, area.y + row)))
    })
}

/// Draws `images`' cells of `screen`, painted at `area`'s top left.
pub fn paint(buffer: &mut Buffer, area: Rect, screen: &TermSnapshot, images: &[ImageCells]) {
    for image in images {
        match image {
            ImageCells::Placeholder {
                id,
                placement,
                col: c0,
                row: r0,
                clip,
            } => {
                for (col, row, at) in cells_of(*clip, screen, area) {
                    let (Ok(ci), Ok(ri)) = (
                        usize::try_from(i32::from(col) - c0),
                        usize::try_from(i32::from(row) - r0),
                    ) else {
                        continue;
                    };
                    let (Some(r), Some(c)) = (DIACRITICS.get(ri), DIACRITICS.get(ci)) else {
                        continue;
                    };
                    if let Some(cell) = buffer.cell_mut(at) {
                        cell.set_symbol(&format!("\u{10EEEE}{r}{c}"));
                        cell.set_fg(rgb(*id));
                        cell.underline_color = rgb(*placement);
                    }
                }
            }
            ImageCells::Label {
                clip,
                width,
                height,
            } => label(
                buffer,
                area,
                screen,
                *clip,
                &format!("[img {width}×{height}]"),
            ),
        }
    }
}

fn rgb(id: u32) -> Color {
    let [_, r, g, b] = id.to_be_bytes();
    Color::Rgb(r, g, b)
}

/// `text`, dim, where an image would be: in a box when `clip` has room.
fn label(buffer: &mut Buffer, area: Rect, screen: &TermSnapshot, clip: CellRect, text: &str) {
    let width = u16::try_from(unicode_width::UnicodeWidthStr::width(text)).unwrap_or(u16::MAX);
    let boxed = clip.rows >= 3 && clip.cols >= width.saturating_add(2);
    let middle = clip.row + i32::from(clip.rows / 2);
    let start = clip.col + clip.cols.saturating_sub(width) / 2;
    let chars: Vec<char> = text.chars().collect();
    for (col, row, at) in cells_of(clip, screen, area) {
        let (top, bottom) = (
            i32::from(row) == clip.row,
            i32::from(row) == clip.row + i32::from(clip.rows) - 1,
        );
        let (left, right) = (col == clip.col, col + 1 == clip.col + clip.cols);
        let symbol = if boxed && (top || bottom || left || right) {
            match (top, bottom, left, right) {
                (true, _, true, _) => '┌',
                (true, _, _, true) => '┐',
                (_, true, true, _) => '└',
                (_, true, _, true) => '┘',
                (true | false, _, false, false) if top || bottom => '─',
                _ => '│',
            }
        } else {
            let line = if boxed { middle } else { clip.row };
            let at_text = if boxed { start } else { clip.col };
            match col.checked_sub(at_text) {
                Some(i) if i32::from(row) == line => {
                    chars.get(usize::from(i)).copied().unwrap_or(' ')
                }
                _ => continue,
            }
        };
        if let Some(cell) = buffer.cell_mut(at) {
            cell.set_char(symbol);
            cell.modifier.insert(Modifier::DIM);
        }
    }
}

/// The diacritics that number a placeholder's row and column, from
/// Kitty's `rowcolumn-diacritics.txt` (as Ghostty lists them).
const DIACRITICS: [char; 297] = [
    '\u{0305}',
    '\u{030D}',
    '\u{030E}',
    '\u{0310}',
    '\u{0312}',
    '\u{033D}',
    '\u{033E}',
    '\u{033F}',
    '\u{0346}',
    '\u{034A}',
    '\u{034B}',
    '\u{034C}',
    '\u{0350}',
    '\u{0351}',
    '\u{0352}',
    '\u{0357}',
    '\u{035B}',
    '\u{0363}',
    '\u{0364}',
    '\u{0365}',
    '\u{0366}',
    '\u{0367}',
    '\u{0368}',
    '\u{0369}',
    '\u{036A}',
    '\u{036B}',
    '\u{036C}',
    '\u{036D}',
    '\u{036E}',
    '\u{036F}',
    '\u{0483}',
    '\u{0484}',
    '\u{0485}',
    '\u{0486}',
    '\u{0487}',
    '\u{0592}',
    '\u{0593}',
    '\u{0594}',
    '\u{0595}',
    '\u{0597}',
    '\u{0598}',
    '\u{0599}',
    '\u{059C}',
    '\u{059D}',
    '\u{059E}',
    '\u{059F}',
    '\u{05A0}',
    '\u{05A1}',
    '\u{05A8}',
    '\u{05A9}',
    '\u{05AB}',
    '\u{05AC}',
    '\u{05AF}',
    '\u{05C4}',
    '\u{0610}',
    '\u{0611}',
    '\u{0612}',
    '\u{0613}',
    '\u{0614}',
    '\u{0615}',
    '\u{0616}',
    '\u{0617}',
    '\u{0657}',
    '\u{0658}',
    '\u{0659}',
    '\u{065A}',
    '\u{065B}',
    '\u{065D}',
    '\u{065E}',
    '\u{06D6}',
    '\u{06D7}',
    '\u{06D8}',
    '\u{06D9}',
    '\u{06DA}',
    '\u{06DB}',
    '\u{06DC}',
    '\u{06DF}',
    '\u{06E0}',
    '\u{06E1}',
    '\u{06E2}',
    '\u{06E4}',
    '\u{06E7}',
    '\u{06E8}',
    '\u{06EB}',
    '\u{06EC}',
    '\u{0730}',
    '\u{0732}',
    '\u{0733}',
    '\u{0735}',
    '\u{0736}',
    '\u{073A}',
    '\u{073D}',
    '\u{073F}',
    '\u{0740}',
    '\u{0741}',
    '\u{0743}',
    '\u{0745}',
    '\u{0747}',
    '\u{0749}',
    '\u{074A}',
    '\u{07EB}',
    '\u{07EC}',
    '\u{07ED}',
    '\u{07EE}',
    '\u{07EF}',
    '\u{07F0}',
    '\u{07F1}',
    '\u{07F3}',
    '\u{0816}',
    '\u{0817}',
    '\u{0818}',
    '\u{0819}',
    '\u{081B}',
    '\u{081C}',
    '\u{081D}',
    '\u{081E}',
    '\u{081F}',
    '\u{0820}',
    '\u{0821}',
    '\u{0822}',
    '\u{0823}',
    '\u{0825}',
    '\u{0826}',
    '\u{0827}',
    '\u{0829}',
    '\u{082A}',
    '\u{082B}',
    '\u{082C}',
    '\u{082D}',
    '\u{0951}',
    '\u{0953}',
    '\u{0954}',
    '\u{0F82}',
    '\u{0F83}',
    '\u{0F86}',
    '\u{0F87}',
    '\u{135D}',
    '\u{135E}',
    '\u{135F}',
    '\u{17DD}',
    '\u{193A}',
    '\u{1A17}',
    '\u{1A75}',
    '\u{1A76}',
    '\u{1A77}',
    '\u{1A78}',
    '\u{1A79}',
    '\u{1A7A}',
    '\u{1A7B}',
    '\u{1A7C}',
    '\u{1B6B}',
    '\u{1B6D}',
    '\u{1B6E}',
    '\u{1B6F}',
    '\u{1B70}',
    '\u{1B71}',
    '\u{1B72}',
    '\u{1B73}',
    '\u{1CD0}',
    '\u{1CD1}',
    '\u{1CD2}',
    '\u{1CDA}',
    '\u{1CDB}',
    '\u{1CE0}',
    '\u{1DC0}',
    '\u{1DC1}',
    '\u{1DC3}',
    '\u{1DC4}',
    '\u{1DC5}',
    '\u{1DC6}',
    '\u{1DC7}',
    '\u{1DC8}',
    '\u{1DC9}',
    '\u{1DCB}',
    '\u{1DCC}',
    '\u{1DD1}',
    '\u{1DD2}',
    '\u{1DD3}',
    '\u{1DD4}',
    '\u{1DD5}',
    '\u{1DD6}',
    '\u{1DD7}',
    '\u{1DD8}',
    '\u{1DD9}',
    '\u{1DDA}',
    '\u{1DDB}',
    '\u{1DDC}',
    '\u{1DDD}',
    '\u{1DDE}',
    '\u{1DDF}',
    '\u{1DE0}',
    '\u{1DE1}',
    '\u{1DE2}',
    '\u{1DE3}',
    '\u{1DE4}',
    '\u{1DE5}',
    '\u{1DE6}',
    '\u{1DFE}',
    '\u{20D0}',
    '\u{20D1}',
    '\u{20D4}',
    '\u{20D5}',
    '\u{20D6}',
    '\u{20D7}',
    '\u{20DB}',
    '\u{20DC}',
    '\u{20E1}',
    '\u{20E7}',
    '\u{20E9}',
    '\u{20F0}',
    '\u{2CEF}',
    '\u{2CF0}',
    '\u{2CF1}',
    '\u{2DE0}',
    '\u{2DE1}',
    '\u{2DE2}',
    '\u{2DE3}',
    '\u{2DE4}',
    '\u{2DE5}',
    '\u{2DE6}',
    '\u{2DE7}',
    '\u{2DE8}',
    '\u{2DE9}',
    '\u{2DEA}',
    '\u{2DEB}',
    '\u{2DEC}',
    '\u{2DED}',
    '\u{2DEE}',
    '\u{2DEF}',
    '\u{2DF0}',
    '\u{2DF1}',
    '\u{2DF2}',
    '\u{2DF3}',
    '\u{2DF4}',
    '\u{2DF5}',
    '\u{2DF6}',
    '\u{2DF7}',
    '\u{2DF8}',
    '\u{2DF9}',
    '\u{2DFA}',
    '\u{2DFB}',
    '\u{2DFC}',
    '\u{2DFD}',
    '\u{2DFE}',
    '\u{2DFF}',
    '\u{A66F}',
    '\u{A67C}',
    '\u{A67D}',
    '\u{A6F0}',
    '\u{A6F1}',
    '\u{A8E0}',
    '\u{A8E1}',
    '\u{A8E2}',
    '\u{A8E3}',
    '\u{A8E4}',
    '\u{A8E5}',
    '\u{A8E6}',
    '\u{A8E7}',
    '\u{A8E8}',
    '\u{A8E9}',
    '\u{A8EA}',
    '\u{A8EB}',
    '\u{A8EC}',
    '\u{A8ED}',
    '\u{A8EE}',
    '\u{A8EF}',
    '\u{A8F0}',
    '\u{A8F1}',
    '\u{AAB0}',
    '\u{AAB2}',
    '\u{AAB3}',
    '\u{AAB7}',
    '\u{AAB8}',
    '\u{AABE}',
    '\u{AABF}',
    '\u{AAC1}',
    '\u{FE20}',
    '\u{FE21}',
    '\u{FE22}',
    '\u{FE23}',
    '\u{FE24}',
    '\u{FE25}',
    '\u{FE26}',
    '\u{10A0F}',
    '\u{10A38}',
    '\u{1D185}',
    '\u{1D186}',
    '\u{1D187}',
    '\u{1D188}',
    '\u{1D189}',
    '\u{1D1AA}',
    '\u{1D1AB}',
    '\u{1D1AC}',
    '\u{1D1AD}',
    '\u{1D242}',
    '\u{1D243}',
    '\u{1D244}',
];

#[cfg(test)]
mod tests;

/// The keys `typed` while the terminal was asked, as the desktop takes
/// keys: text, Enter, Tab, Backspace, Escape, Ctrl with a letter, and the
/// arrows. Other sequences, rare in those few milliseconds, are dropped.
#[must_use]
pub fn typed_keys(typed: &[u8]) -> Vec<ratatui::crossterm::event::KeyEvent> {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut keys = Vec::new();
    let text = String::from_utf8_lossy(typed);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let key = match c {
            '\r' | '\n' => KeyEvent::from(KeyCode::Enter),
            '\t' => KeyEvent::from(KeyCode::Tab),
            '\u{7f}' | '\u{8}' => KeyEvent::from(KeyCode::Backspace),
            '\u{1b}' if chars.peek() == Some(&'[') => {
                chars.next();
                let mut body = String::new();
                while let Some(&next) = chars.peek() {
                    chars.next();
                    if next.is_ascii_alphabetic() || next == '~' {
                        body.push(next);
                        break;
                    }
                    body.push(next);
                }
                match body.as_str() {
                    "A" => KeyEvent::from(KeyCode::Up),
                    "B" => KeyEvent::from(KeyCode::Down),
                    "C" => KeyEvent::from(KeyCode::Right),
                    "D" => KeyEvent::from(KeyCode::Left),
                    _ => continue,
                }
            }
            '\u{1b}' => KeyEvent::from(KeyCode::Esc),
            '\u{1}'..='\u{1a}' => KeyEvent::new(
                KeyCode::Char(char::from(b'a' + u8::try_from(c).unwrap_or(1) - 1)),
                KeyModifiers::CONTROL,
            ),
            c if c.is_control() => continue,
            c => KeyEvent::from(KeyCode::Char(c)),
        };
        keys.push(key);
    }
    keys
}
