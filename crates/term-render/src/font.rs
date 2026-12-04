//! Fonts (design §9): the bundled `JetBrains Mono` (upright and italic, both
//! variable in weight), then the bundled Symbols Nerd Font Mono, then
//! whatever the platform finds for the text (CJK, emoji …). Cell metrics
//! come from the primary font alone, so every fallback is fitted to its
//! grid.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "font units and pixels: pixel sizes and positions stay far below 2^23, rounded on purpose"
)]

use std::collections::HashMap;
use std::sync::Arc;

use read_fonts::model::Font;
use read_fonts::types::Tag;
use read_fonts::{FontRef, TableProvider as _};

/// A font file's bytes, shared between the shaper and the rasteriser.
pub type FontData = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// One font of a file (a collection holds several).
#[derive(Clone)]
pub struct FontFile {
    pub data: FontData,
    pub index: u32,
}

impl std::fmt::Debug for FontFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontFile")
            .field("bytes", &(*self.data).as_ref().len())
            .field("index", &self.index)
            .finish()
    }
}

/// The fonts that ship with the app.
#[derive(Clone, Debug)]
pub struct Bundled {
    /// `JetBrains Mono`, upright, variable in `wght`.
    pub regular: FontFile,
    /// `JetBrains Mono`, italic, variable in `wght`.
    pub italic: FontFile,
    /// Symbols Nerd Font Mono.
    pub symbols: FontFile,
}

/// Where a system font lives, as the platform names it: a file and the
/// font's index in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SystemFont {
    pub path: String,
    pub index: u32,
}

/// The platform's font matching, asked for text the bundled fonts cannot
/// draw (Android: `AFontMatcher`).
pub trait Fallback: Send {
    /// The font the platform draws `text` (one grapheme) with.
    fn find(&mut self, text: &str, bold: bool, italic: bool) -> Option<SystemFont>;
    /// The bytes of `font`'s file.
    fn load(&mut self, font: &SystemFont) -> Option<FontData>;
}

/// Bold and italic as a cell asks for them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Slant {
    pub bold: bool,
    pub italic: bool,
}

/// Where a face came from: decides how a glyph sits in its cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// `JetBrains Mono`: its advance is the cell.
    Primary,
    /// Nerd symbols, system fonts: centred in the cells they are given.
    Fallback,
}

pub(crate) type FaceId = usize;

/// A font file opened at the weights the grid uses.
pub(crate) struct Face {
    pub(crate) data: FontData,
    pub(crate) index: u32,
    /// At its regular and its bold weight (the same font when it has no
    /// `wght` axis).
    pub(crate) regular: Font,
    pub(crate) bold: Font,
    /// Each weight's variation coordinates, as the rasteriser takes them.
    pub(crate) coords: [Vec<i16>; 2],
    /// Bold must be drawn emboldened: the font has no weight axis.
    pub(crate) fake_bold: bool,
    /// Italic must be drawn slanted: the face is upright.
    pub(crate) upright: bool,
    /// Draws in colour (COLR, CBDT or sbix): its glyphs go to an RGBA page.
    pub(crate) color: bool,
    pub(crate) origin: Origin,
}

impl Face {
    fn open(file: &FontFile, origin: Origin, upright: bool) -> Option<Self> {
        let regular = Font::new(file.data.clone(), file.index)?;
        let bytes: &[u8] = (*file.data).as_ref();
        let raw = FontRef::from_index(bytes, file.index).ok()?;
        let has = |tag: &[u8; 4]| raw.table_data(Tag::new(tag)).is_some();
        let color = has(b"COLR") || has(b"CBDT") || has(b"sbix");
        let weighted = regular.axes().iter().any(|a| a.tag() == Tag::new(b"wght"));
        let at = |weight: f32| {
            regular
                .instance_builder()
                .variations([(Tag::new(b"wght"), weight)])
                .build()
        };
        let (regular, bold) = if weighted {
            (at(400.0), at(700.0))
        } else {
            (regular.clone(), regular)
        };
        let raw_coords = |f: &Font| f.normalized_coords().iter().map(|c| c.to_bits()).collect();
        let coords = [raw_coords(&regular), raw_coords(&bold)];
        Some(Self {
            data: file.data.clone(),
            index: file.index,
            regular,
            bold,
            coords,
            fake_bold: !weighted && !color,
            upright,
            color,
            origin,
        })
    }

    pub(crate) fn font(&self, bold: bool) -> &Font {
        if bold { &self.bold } else { &self.regular }
    }

    pub(crate) fn coords(&self, bold: bool) -> &[i16] {
        &self.coords[usize::from(bold)]
    }

    /// Whether every character `text` must show is in the font.
    fn covers(&self, text: &str) -> bool {
        let map = self.regular.charmap();
        text.chars()
            .filter(|c| !invisible(*c))
            .all(|c| map.map_unicode(c).is_some())
    }
}

/// Joiners, variation selectors and tags: shaped, but never looked up on
/// their own.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{200C}' | '\u{200D}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{E0020}'..='\u{E007F}'
        | '\u{E0100}'..='\u{E01EF}'
    )
}

/// The grid every glyph is fitted to, in whole device pixels so cells
/// never leave seams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    /// The font size, in device pixels per em.
    pub px: u32,
    pub cell_w: u32,
    pub cell_h: u32,
    /// From the cell's top.
    pub baseline: u32,
    /// The underline's top, from the cell's top.
    pub underline_y: u32,
    pub underline_h: u32,
    /// The strikethrough's top, from the cell's top.
    pub strike_y: u32,
    pub strike_h: u32,
}

impl Metrics {
    fn of(face: &Face, px: u32) -> Self {
        let bytes: &[u8] = (*face.data).as_ref();
        let raw = FontRef::from_index(bytes, face.index).expect("opened before");
        let upem = f32::from(face.regular.units_per_em());
        let scale = px as f32 / upem;
        let (ascent, descent, gap) = raw.hhea().map_or((0.8 * upem, -0.2 * upem, 0.0), |h| {
            (
                f32::from(h.ascender().to_i16()),
                f32::from(h.descender().to_i16()),
                f32::from(h.line_gap().to_i16()),
            )
        });
        let zero = face
            .regular
            .charmap()
            .map_unicode('0')
            .and_then(|g| raw.hmtx().ok()?.advance(g))
            .map_or(0.6 * upem, f32::from);
        let cell_w = ((zero * scale).round() as u32).max(1);
        let cell_h = (((ascent - descent + gap) * scale).round() as u32).max(2);
        let baseline = (((ascent + gap / 2.0) * scale).round() as u32).min(cell_h - 1);
        let thickness = |units: f32| ((units * scale).round() as u32).max(1);
        let (underline_y, underline_h) = raw.post().map_or((baseline + 1, 1), |p| {
            let h = thickness(f32::from(p.underline_thickness().to_i16()));
            let below = (-f32::from(p.underline_position().to_i16()) * scale).round();
            let top = (baseline as f32 + below - h as f32 / 2.0).round().max(0.0) as u32;
            (top.min(cell_h - h.min(cell_h)), h)
        });
        let (strike_y, strike_h) = raw.os2().map_or((baseline * 2 / 3, underline_h), |os2| {
            let h = thickness(f32::from(os2.y_strikeout_size()));
            let up = f32::from(os2.y_strikeout_position()) * scale;
            let top = (baseline as f32 - up - h as f32 / 2.0).round().max(0.0) as u32;
            (top.min(cell_h - h.min(cell_h)), h)
        });
        Self {
            px,
            cell_w,
            cell_h,
            baseline,
            underline_y,
            underline_h,
            strike_y,
            strike_h,
        }
    }
}

/// Emoji or text presentation a grapheme asks for.
fn wants_emoji(text: &str) -> bool {
    text.contains('\u{FE0F}')
}

/// The fonts a terminal draws with and the system fonts found so far.
pub(crate) struct Fonts {
    pub(crate) faces: Vec<Face>,
    fallback: Box<dyn Fallback>,
    /// System fonts already open, by where they live.
    opened: HashMap<SystemFont, Option<FaceId>>,
    /// The face for each grapheme asked about, `None` for none.
    picked: HashMap<(Box<str>, Slant), Option<FaceId>>,
    pub(crate) metrics: Metrics,
}

const REGULAR: FaceId = 0;
const ITALIC: FaceId = 1;
const SYMBOLS: FaceId = 2;

impl std::fmt::Debug for Fonts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fonts")
            .field("faces", &self.faces.len())
            .field("metrics", &self.metrics)
            .finish_non_exhaustive()
    }
}

/// A bundled font did not open.
#[derive(Debug, thiserror::Error)]
#[error("the bundled {0} font is unreadable")]
pub struct BadFont(&'static str);

impl Fonts {
    pub(crate) fn new(
        bundled: &Bundled,
        fallback: Box<dyn Fallback>,
        px: u32,
    ) -> Result<Self, BadFont> {
        let regular =
            Face::open(&bundled.regular, Origin::Primary, true).ok_or(BadFont("regular"))?;
        let italic =
            Face::open(&bundled.italic, Origin::Primary, false).ok_or(BadFont("italic"))?;
        let symbols =
            Face::open(&bundled.symbols, Origin::Fallback, true).ok_or(BadFont("symbols"))?;
        let metrics = Metrics::of(&regular, px.max(1));
        Ok(Self {
            faces: vec![regular, italic, symbols],
            fallback,
            opened: HashMap::new(),
            picked: HashMap::new(),
            metrics,
        })
    }

    /// Another size: every glyph must be drawn again.
    pub(crate) fn resize(&mut self, px: u32) {
        self.metrics = self.metrics_at(px);
    }

    /// The grid at another size, without changing this one.
    pub(crate) fn metrics_at(&self, px: u32) -> Metrics {
        Metrics::of(&self.faces[REGULAR], px.max(1))
    }

    /// The face that draws `text`: the primary font for its slant, the
    /// symbols, then the system. A grapheme asking for emoji presentation
    /// skips straight to the system, which knows its emoji font.
    pub(crate) fn pick(&mut self, text: &str, slant: Slant) -> Option<FaceId> {
        if let Some(found) = self.picked.get(&(text.into(), slant)) {
            return *found;
        }
        let primary = if slant.italic { ITALIC } else { REGULAR };
        let found = if !wants_emoji(text) && self.faces[primary].covers(text) {
            Some(primary)
        } else if !wants_emoji(text) && self.faces[SYMBOLS].covers(text) {
            Some(SYMBOLS)
        } else {
            self.system(text, slant)
        };
        self.picked.insert((text.into(), slant), found);
        found
    }

    fn system(&mut self, text: &str, slant: Slant) -> Option<FaceId> {
        let font = self.fallback.find(text, slant.bold, slant.italic)?;
        if let Some(open) = self.opened.get(&font) {
            return open.filter(|f| self.faces[*f].covers(text));
        }
        let face = self.fallback.load(&font).and_then(|data| {
            let file = FontFile {
                data,
                index: font.index,
            };
            Face::open(&file, Origin::Fallback, true)
        });
        let id = face.map(|face| {
            self.faces.push(face);
            self.faces.len() - 1
        });
        self.opened.insert(font, id);
        id.filter(|f| self.faces[*f].covers(text))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The fonts the app bundles, read from its resources.
    pub(crate) fn bundled() -> Bundled {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../apps/android/ui/src/main/res/font/"
        );
        let file = |name: &str| FontFile {
            data: Arc::new(std::fs::read(format!("{dir}{name}")).unwrap()),
            index: 0,
        };
        Bundled {
            regular: file("jetbrains_mono.ttf"),
            italic: file("jetbrains_mono_italic.ttf"),
            symbols: file("symbols_nerd_font_mono.ttf"),
        }
    }

    /// A platform with no fonts of its own.
    #[derive(Debug)]
    pub(crate) struct Nothing;

    impl Fallback for Nothing {
        fn find(&mut self, _: &str, _: bool, _: bool) -> Option<SystemFont> {
            None
        }
        fn load(&mut self, _: &SystemFont) -> Option<FontData> {
            None
        }
    }

    /// A platform whose only font is the bundled symbols, under a path.
    struct SymbolsOnly(FontData, u32);

    impl Fallback for SymbolsOnly {
        fn find(&mut self, _: &str, _: bool, _: bool) -> Option<SystemFont> {
            Some(SystemFont {
                path: "/system/fonts/Symbols.ttf".to_owned(),
                index: 0,
            })
        }
        fn load(&mut self, _: &SystemFont) -> Option<FontData> {
            self.1 += 1;
            Some(self.0.clone())
        }
    }

    #[test]
    fn the_grid_comes_from_jetbrains_mono() {
        let fonts = Fonts::new(&bundled(), Box::new(Nothing), 32).unwrap();
        let m = fonts.metrics;
        // 600/1000 em wide, 1020 + 300 units tall.
        assert_eq!((m.cell_w, m.cell_h, m.baseline), (19, 42, 33));
        assert!(m.underline_y > m.baseline && m.underline_y + m.underline_h <= m.cell_h);
        assert!(m.strike_y < m.baseline);
        assert!(!fonts.faces[REGULAR].fake_bold);
    }

    #[test]
    fn text_goes_to_the_first_font_that_has_it() {
        let mut fonts = Fonts::new(&bundled(), Box::new(Nothing), 32).unwrap();
        let upright = Slant::default();
        let italic = Slant {
            italic: true,
            ..Slant::default()
        };
        assert_eq!(fonts.pick("a", upright), Some(REGULAR));
        assert_eq!(fonts.pick("a", italic), Some(ITALIC));
        assert_eq!(fonts.pick("e\u{301}", upright), Some(REGULAR));
        assert_eq!(fonts.pick("\u{f09b}", upright), Some(SYMBOLS));
        assert_eq!(fonts.pick("中", upright), None);
    }

    #[test]
    fn a_system_font_opens_once_and_draws_only_what_it_has() {
        let symbols = bundled().symbols.data;
        let mut fonts = Fonts::new(&bundled(), Box::new(SymbolsOnly(symbols, 0)), 32).unwrap();
        // Emoji presentation skips the bundled fonts, even for a symbol
        // they have; the system's font is the symbols again, opened once.
        let first = fonts.pick("\u{f09b}\u{FE0F}", Slant::default());
        assert_eq!(first, Some(3));
        assert_eq!(fonts.pick("\u{e0b0}\u{FE0F}", Slant::default()), Some(3));
        // The system's answer is not trusted blindly.
        assert_eq!(fonts.pick("中", Slant::default()), None);
        assert_eq!(fonts.faces.len(), 4);
    }
}
