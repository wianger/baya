//! Glyph atlases (design §9): coverage glyphs on R8 pages, colour glyphs
//! on RGBA pages, each page a grid of cell-sized slots for glyphs one or
//! two cells wide. A glyph is drawn once and reused until it has gone
//! unused for longest and its slot is needed: every glyph on screen is
//! marked used each frame before anything new is placed, so a slot is
//! never taken from under a row that still shows it.

use std::collections::HashMap;

use crate::font::Slant;
use crate::raster::{Bitmap, Kind, Line};

/// What a slot holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    Text {
        text: Box<str>,
        slant: Slant,
        cols: u8,
    },
    Line {
        line: Line,
        cols: u8,
    },
}

impl Key {
    fn cols(&self) -> u8 {
        match self {
            Self::Text { cols, .. } | Self::Line { cols, .. } => *cols,
        }
    }
}

/// A slot: which atlas, which page, which place on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Slot {
    pub(crate) kind: Kind,
    pub(crate) page: u32,
    index: u32,
}

/// Where a glyph is on its page, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Placed {
    pub(crate) slot: Slot,
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

/// Pixels to copy onto a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Upload {
    pub(crate) kind: Kind,
    pub(crate) page: u32,
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) bitmap: Bitmap,
}

struct Page {
    /// How many cells wide its slots are.
    cols: u8,
    slots: Vec<Option<(Key, u64)>>,
}

struct Pages {
    max: u32,
    list: Vec<Page>,
}

/// What became of a glyph asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    /// Nothing to draw (a space, a blank).
    Blank,
    At(Placed),
}

/// How full the atlases are, for the diagnostics page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtlasStats {
    pub mask_pages: u32,
    pub color_pages: u32,
    pub glyphs: u32,
    /// Glyphs not drawn because every slot was on screen.
    pub overflowed: u64,
    pub evicted: u64,
}

pub(crate) struct Atlas {
    side: u32,
    cell: (u32, u32),
    mask: Pages,
    color: Pages,
    entries: HashMap<Key, Entry>,
    frame: u64,
    uploads: Vec<Upload>,
    overflowed: u64,
    evicted: u64,
}

impl std::fmt::Debug for Atlas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Atlas")
            .field("side", &self.side)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Atlas {
    /// Pages `side` pixels square, at most `mask_pages` R8 and
    /// `color_pages` RGBA, for cells `cell` big.
    pub(crate) fn new(side: u32, mask_pages: u32, color_pages: u32, cell: (u32, u32)) -> Self {
        Self {
            side,
            cell,
            mask: Pages {
                max: mask_pages,
                list: Vec::new(),
            },
            color: Pages {
                max: color_pages,
                list: Vec::new(),
            },
            entries: HashMap::new(),
            frame: 0,
            uploads: Vec::new(),
            overflowed: 0,
            evicted: 0,
        }
    }

    pub(crate) fn side(&self) -> u32 {
        self.side
    }

    pub(crate) fn max_pages(&self, kind: Kind) -> u32 {
        self.pages(kind).max
    }

    /// Cells of another size: every glyph is forgotten.
    pub(crate) fn reset(&mut self, cell: (u32, u32)) {
        self.cell = cell;
        self.mask.list.clear();
        self.color.list.clear();
        self.entries.clear();
        self.uploads.clear();
    }

    /// A new frame: what it marks used is safe from eviction until the next.
    pub(crate) fn begin_frame(&mut self) {
        self.frame += 1;
    }

    /// `slot` is on screen this frame.
    pub(crate) fn touch(&mut self, slot: Slot) {
        let frame = self.frame;
        let page = &mut self.pages_mut(slot.kind).list[slot.page as usize];
        if let Some((_, used)) = &mut page.slots[slot.index as usize] {
            *used = frame;
        }
    }

    /// Where `key` is drawn, drawing it with `draw` if it is new. `None`
    /// when it shows nothing, or when every slot is on screen.
    pub(crate) fn get(&mut self, key: &Key, draw: impl FnOnce() -> Bitmap) -> Option<Placed> {
        if let Some(entry) = self.entries.get(key) {
            return match *entry {
                Entry::Blank => None,
                Entry::At(placed) => {
                    self.touch(placed.slot);
                    Some(placed)
                }
            };
        }
        let bitmap = draw();
        if bitmap.is_blank() {
            self.entries.insert(key.clone(), Entry::Blank);
            return None;
        }
        let Some(slot) = self.allocate(bitmap.kind, key) else {
            self.overflowed += 1;
            return None;
        };
        let placed = self.place(slot, key.cols());
        self.uploads.push(Upload {
            kind: bitmap.kind,
            page: slot.page,
            x: placed.x,
            y: placed.y,
            bitmap,
        });
        self.entries.insert(key.clone(), Entry::At(placed));
        Some(placed)
    }

    /// Pixels to copy onto the pages before the next draw.
    pub(crate) fn take_uploads(&mut self) -> Vec<Upload> {
        std::mem::take(&mut self.uploads)
    }

    pub(crate) fn stats(&self) -> AtlasStats {
        let count = |p: &Pages| u32::try_from(p.list.len()).unwrap_or(u32::MAX);
        AtlasStats {
            mask_pages: count(&self.mask),
            color_pages: count(&self.color),
            glyphs: u32::try_from(
                self.entries
                    .values()
                    .filter(|e| matches!(e, Entry::At(_)))
                    .count(),
            )
            .unwrap_or(u32::MAX),
            overflowed: self.overflowed,
            evicted: self.evicted,
        }
    }

    fn pages(&self, kind: Kind) -> &Pages {
        match kind {
            Kind::Mask => &self.mask,
            Kind::Color => &self.color,
        }
    }

    fn pages_mut(&mut self, kind: Kind) -> &mut Pages {
        match kind {
            Kind::Mask => &mut self.mask,
            Kind::Color => &mut self.color,
        }
    }

    /// How many slots of `cols` cells fit on a page across and down.
    fn grid(&self, cols: u8) -> (u32, u32) {
        let w = self.cell.0 * u32::from(cols);
        (self.side / w.max(1), self.side / self.cell.1.max(1))
    }

    fn place(&self, slot: Slot, cols: u8) -> Placed {
        let (across, _) = self.grid(cols);
        let (w, h) = (self.cell.0 * u32::from(cols), self.cell.1);
        Placed {
            slot,
            x: slot.index % across * w,
            y: slot.index / across * h,
            w,
            h,
        }
    }

    fn allocate(&mut self, kind: Kind, key: &Key) -> Option<Slot> {
        let cols = key.cols();
        let (across, down) = self.grid(cols);
        let capacity = (across * down) as usize;
        if capacity == 0 {
            return None;
        }
        let frame = self.frame;
        let pages = self.pages_mut(kind);
        // A free slot on a page of this width.
        for (p, page) in pages.list.iter_mut().enumerate() {
            if page.cols != cols {
                continue;
            }
            if let Some(i) = page.slots.iter().position(Option::is_none) {
                page.slots[i] = Some((key.clone(), frame));
                return Some(slot(kind, p, i));
            }
        }
        // A new page.
        if u32::try_from(pages.list.len()).unwrap_or(u32::MAX) < pages.max {
            let mut slots = vec![None; capacity];
            slots[0] = Some((key.clone(), frame));
            pages.list.push(Page { cols, slots });
            return Some(slot(kind, pages.list.len() - 1, 0));
        }
        // The slot unused for longest, if it is not on screen.
        let (p, i, used) = pages
            .list
            .iter()
            .enumerate()
            .filter(|(_, page)| page.cols == cols)
            .flat_map(|(p, page)| {
                page.slots
                    .iter()
                    .enumerate()
                    .filter_map(move |(i, s)| s.as_ref().map(|(_, used)| (p, i, *used)))
            })
            .min_by_key(|(_, _, used)| *used)?;
        if used >= frame {
            return None;
        }
        let (old, _) = pages.list[p].slots[i].replace((key.clone(), frame))?;
        self.entries.remove(&old);
        self.evicted += 1;
        Some(slot(kind, p, i))
    }
}

fn slot(kind: Kind, page: usize, index: usize) -> Slot {
    Slot {
        kind,
        page: u32::try_from(page).unwrap_or(u32::MAX),
        index: u32::try_from(index).unwrap_or(u32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> Key {
        Key::Text {
            text: text.into(),
            slant: Slant::default(),
            cols: 1,
        }
    }

    fn ink(kind: Kind) -> impl FnOnce() -> Bitmap {
        move || Bitmap {
            w: 10,
            h: 20,
            kind,
            pixels: vec![255; 200 * if kind == Kind::Color { 4 } else { 1 }],
        }
    }

    #[test]
    fn a_glyph_is_drawn_once_and_blanks_take_no_slot() {
        // Two slots a page, one page.
        let mut atlas = Atlas::new(20, 1, 1, (10, 20));
        atlas.begin_frame();
        let a = atlas.get(&key("a"), ink(Kind::Mask)).unwrap();
        assert_eq!((a.x, a.y, a.w, a.h), (0, 0, 10, 20));
        assert_eq!(atlas.get(&key("a"), || unreachable!()), Some(a));
        let blank = || Bitmap {
            w: 10,
            h: 20,
            kind: Kind::Mask,
            pixels: vec![0; 200],
        };
        assert_eq!(atlas.get(&key(" "), blank), None);
        assert_eq!(atlas.get(&key(" "), || unreachable!()), None);
        let uploads = atlas.take_uploads();
        assert_eq!(uploads.len(), 1);
        assert_eq!(atlas.stats().glyphs, 1);
    }

    #[test]
    fn the_least_recently_shown_glyph_gives_up_its_slot_but_never_one_on_screen() {
        let mut atlas = Atlas::new(20, 1, 1, (10, 20));
        atlas.begin_frame();
        let a = atlas.get(&key("a"), ink(Kind::Mask)).unwrap();
        let b = atlas.get(&key("b"), ink(Kind::Mask)).unwrap();
        // Full, and both on screen this frame: nothing gives way.
        assert_eq!(atlas.get(&key("c"), ink(Kind::Mask)), None);
        assert_eq!(atlas.stats().overflowed, 1);
        // Next frame only `b` is still shown: `a` goes.
        atlas.begin_frame();
        atlas.touch(b.slot);
        let c = atlas.get(&key("c"), ink(Kind::Mask)).unwrap();
        assert_eq!(c.slot, a.slot);
        assert_eq!(atlas.stats().evicted, 1);
        // `a` is drawn again when it comes back.
        atlas.begin_frame();
        atlas.touch(c.slot);
        let again = std::cell::Cell::new(false);
        atlas.get(&key("a"), || {
            again.set(true);
            ink(Kind::Mask)()
        });
        assert!(again.get());
    }

    #[test]
    fn colour_and_wide_glyphs_have_pages_of_their_own() {
        let mut atlas = Atlas::new(20, 2, 1, (10, 20));
        atlas.begin_frame();
        let narrow = atlas.get(&key("a"), ink(Kind::Mask)).unwrap();
        let wide_key = Key::Text {
            text: "中".into(),
            slant: Slant::default(),
            cols: 2,
        };
        let wide = atlas
            .get(&wide_key, || Bitmap {
                w: 20,
                h: 20,
                kind: Kind::Mask,
                pixels: vec![255; 400],
            })
            .unwrap();
        assert_ne!(wide.slot.page, narrow.slot.page);
        assert_eq!((wide.w, wide.h), (20, 20));
        let emoji = atlas.get(&key("😀"), ink(Kind::Color)).unwrap();
        assert_eq!((emoji.slot.kind, emoji.slot.page), (Kind::Color, 0));
        let stats = atlas.stats();
        assert_eq!((stats.mask_pages, stats.color_pages), (2, 1));
    }
}
