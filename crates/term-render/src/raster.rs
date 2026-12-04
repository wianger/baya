//! One grapheme drawn into exactly the cells it covers (design §9): shaped
//! by harfrust, rasterised by vello. A glyph wider or taller than its
//! cells is scaled down and centred; one that only pokes out is nudged
//! in. Lines and blocks that must meet their neighbours are drawn by hand.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::many_single_char_names,
    reason = "glyph geometry: pixel sizes far below 2^23, named x, y, w, h"
)]

use std::sync::Arc;

use harfrust::{Buffer, ShapeOptions, ShaperFont};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::kurbo::{Affine, BezPath, Cap, Diagonal2, Point, Rect, Stroke};
use vello_cpu::peniko::{Blob, FontData};
use vello_cpu::{Glyph, Pixmap, RenderContext, Resources};

use crate::boxes::{self, Shape};
use crate::font::{Face, Fonts, Metrics, Origin, Slant};

/// How an atlas page stores a glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    /// Coverage only (one byte a pixel), tinted with the cell's colour.
    Mask,
    /// Its own colours (premultiplied RGBA).
    Color,
}

/// A glyph's pixels, exactly `cols` cells wide and one cell tall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bitmap {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) kind: Kind,
    pub(crate) pixels: Vec<u8>,
}

impl Bitmap {
    /// Whether nothing would show.
    #[must_use]
    pub(crate) fn is_blank(&self) -> bool {
        self.pixels.iter().all(|p| *p == 0)
    }
}

/// Lines drawn under or through text, made once per cell size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Line {
    Curly,
    Dotted,
    Dashed,
}

/// Draws glyphs; holds vello's caches between them.
pub(crate) struct Raster {
    resources: Resources,
    vello_fonts: Vec<Option<FontData>>,
}

impl std::fmt::Debug for Raster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Raster").finish_non_exhaustive()
    }
}

const WHITE: AlphaColor<Srgb> = AlphaColor::WHITE;

/// How much italic leans, as a fraction of height.
const SLANT: f64 = 0.2;
/// How far past its cells a glyph may poke before it is shrunk.
const SLACK: f64 = 1.0;

impl Raster {
    pub(crate) fn new() -> Self {
        Self {
            resources: Resources::new(),
            vello_fonts: Vec::new(),
        }
    }

    /// `text` in `cols` cells. Text no font has is drawn as an empty box.
    pub(crate) fn text(
        &mut self,
        fonts: &mut Fonts,
        text: &str,
        slant: Slant,
        cols: u32,
    ) -> Bitmap {
        let m = fonts.metrics;
        let (w, h) = (cols * m.cell_w, m.cell_h);
        if let Some(shape) = single(text).and_then(boxes::shape) {
            return mask(&mut self.resources, w, h, |ctx| {
                draw_shape(ctx, shape, w, h, m);
            });
        }
        let Some(face) = fonts.pick(text, slant) else {
            return mask(&mut self.resources, w, h, |ctx| tofu(ctx, w, h, m));
        };
        let face_ref = &fonts.faces[face];
        let run = Run::shape(face_ref, text, slant, m);
        let data = self.vello_font(face, face_ref);
        let kind = if face_ref.color {
            Kind::Color
        } else {
            Kind::Mask
        };
        // Where the pen starts: the primary font's advance is the cell; any
        // other font is centred in the cells it is given.
        let pen_x = match face_ref.origin {
            Origin::Primary => 0.0,
            Origin::Fallback => (f64::from(w) - run.advance) / 2.0,
        };
        let pen = Point::new(pen_x, f64::from(m.baseline));
        let place = self
            .measure(&run, face_ref, &data, slant, m, w, h)
            .map_or(Affine::translate(pen.to_vec2()), |ink| fit(ink, pen, w, h));
        let mut ctx = RenderContext::new(to_u16(w), to_u16(h));
        draw_run(
            &mut ctx,
            &mut self.resources,
            &run,
            face_ref,
            &data,
            slant,
            m,
            place,
        );
        finish(&mut ctx, &mut self.resources, w, h, kind)
    }

    /// A line under or through `cols` cells.
    pub(crate) fn line(&mut self, metrics: &Metrics, line: Line, cols: u32) -> Bitmap {
        let (w, h) = (cols * metrics.cell_w, metrics.cell_h);
        mask(&mut self.resources, w, h, |ctx| {
            draw_line(ctx, line, w, metrics);
        })
    }

    fn vello_font(&mut self, id: usize, face: &Face) -> FontData {
        if self.vello_fonts.len() <= id {
            self.vello_fonts.resize(id + 1, None);
        }
        self.vello_fonts[id]
            .get_or_insert_with(|| FontData::new(Blob::new(Arc::clone(&face.data)), face.index))
            .clone()
    }

    /// The box the glyphs' ink covers, relative to the pen.
    #[expect(clippy::too_many_arguments, reason = "one glyph's whole description")]
    fn measure(
        &mut self,
        run: &Run,
        face: &Face,
        data: &FontData,
        slant: Slant,
        m: Metrics,
        w: u32,
        h: u32,
    ) -> Option<Rect> {
        // A canvas three times the cells, the pen in the middle one.
        let (cw, ch) = (w * 3, h * 3);
        let pen = Point::new(f64::from(w), f64::from(h + m.baseline));
        let mut ctx = RenderContext::new(to_u16(cw), to_u16(ch));
        draw_run(
            &mut ctx,
            &mut self.resources,
            run,
            face,
            data,
            slant,
            m,
            Affine::translate(pen.to_vec2()),
        );
        let mut pixmap = Pixmap::new(to_u16(cw), to_u16(ch));
        ctx.flush();
        ctx.render(&mut pixmap, &mut self.resources);
        let alpha: Vec<u8> = pixmap
            .data_as_u8_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[3])
            .collect();
        ink(&alpha, cw, ch).map(|r| r - pen.to_vec2())
    }
}

/// `text` when it is one character.
fn single(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// Glyphs placed in pixels relative to the pen.
struct Run {
    glyphs: Vec<Glyph>,
    advance: f64,
}

impl Run {
    fn shape(face: &Face, text: &str, slant: Slant, m: Metrics) -> Self {
        let font = face.font(slant.bold);
        let upem = font.units_per_em();
        let shaper = ShaperFont::new(font).with_scale(i32::from(upem));
        let mut buffer = Buffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        let outcome = harfrust::shape(&shaper, &mut buffer, ShapeOptions::new());
        let k = f64::from(m.px) / f64::from(upem);
        let mut x = 0.0;
        let mut glyphs = Vec::new();
        if outcome.is_ok() {
            for (info, pos) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
                glyphs.push(Glyph {
                    id: info.glyph_id,
                    x: (x + f64::from(pos.x_offset) * k) as f32,
                    y: (-f64::from(pos.y_offset) * k) as f32,
                });
                x += f64::from(pos.x_advance) * k;
            }
        }
        Self { glyphs, advance: x }
    }
}

#[expect(clippy::too_many_arguments, reason = "one glyph's whole description")]
fn draw_run(
    ctx: &mut RenderContext,
    resources: &mut Resources,
    run: &Run,
    face: &Face,
    data: &FontData,
    slant: Slant,
    m: Metrics,
    place: Affine,
) {
    ctx.set_paint(WHITE);
    ctx.set_transform(place);
    let mut builder = ctx
        .glyph_run(resources, data)
        .font_size(m.px as f32)
        .normalized_coords(face.coords(slant.bold))
        .hint(!face.color && !scaled(place));
    if slant.italic && face.upright && !face.color {
        // Lean the top right: y grows downwards.
        builder = builder.glyph_transform(Affine::new([1.0, 0.0, -SLANT, 1.0, 0.0, 0.0]));
    }
    if slant.bold && face.fake_bold {
        let amount = (f64::from(m.px) / 40.0).max(0.5);
        builder = builder.font_embolden(glifo::FontEmbolden::new(Diagonal2::new(amount, amount)));
    }
    // A glyph the font cannot draw leaves its cells blank, as the font says.
    let _ = builder.fill_glyphs(run.glyphs.iter().copied());
}

/// Whether `place` scales: hinting only helps glyphs drawn at their size.
#[expect(clippy::float_cmp, reason = "an unscaled transform holds exactly 1")]
fn scaled(place: Affine) -> bool {
    place.as_coeffs()[0] != 1.0
}

/// Where the glyphs go so their ink stays in the `w`×`h` box: as the pen
/// says when it fits, nudged in when it pokes out a little, scaled down and
/// centred when it is too big.
fn fit(ink: Rect, pen: Point, w: u32, h: u32) -> Affine {
    let (w, h) = (f64::from(w), f64::from(h));
    if ink.width() > w + SLACK || ink.height() > h + SLACK {
        let s = (w / ink.width()).min(h / ink.height());
        let x = (w - ink.width() * s) / 2.0 - ink.x0 * s;
        let y = (h - ink.height() * s) / 2.0 - ink.y0 * s;
        return Affine::translate((x, y)) * Affine::scale(s);
    }
    let nudge = |lo: f64, hi: f64, size: f64| {
        if lo < -SLACK {
            -lo
        } else if hi > size + SLACK {
            size - hi
        } else {
            0.0
        }
    };
    let ink = ink + pen.to_vec2();
    let dx = nudge(ink.x0, ink.x1, w);
    let dy = nudge(ink.y0, ink.y1, h);
    Affine::translate((pen.x + dx, pen.y + dy))
}

/// The smallest box holding every visible pixel of an `alpha` image.
fn ink(alpha: &[u8], w: u32, h: u32) -> Option<Rect> {
    let (w, h) = (w as usize, h as usize);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if alpha[y * w + x] > 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x0 < x1).then(|| Rect::new(x0 as f64, y0 as f64, x1 as f64, y1 as f64))
}

fn to_u16(v: u32) -> u16 {
    u16::try_from(v).unwrap_or(u16::MAX)
}

fn finish(
    ctx: &mut RenderContext,
    resources: &mut Resources,
    w: u32,
    h: u32,
    kind: Kind,
) -> Bitmap {
    let mut pixmap = Pixmap::new(to_u16(w), to_u16(h));
    ctx.flush();
    ctx.render(&mut pixmap, resources);
    let rgba = pixmap.data_as_u8_slice();
    let pixels = match kind {
        Kind::Mask => rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect(),
        Kind::Color => rgba.to_vec(),
    };
    Bitmap { w, h, kind, pixels }
}

/// A coverage bitmap drawn by `draw` in white.
fn mask(
    resources: &mut Resources,
    w: u32,
    h: u32,
    draw: impl FnOnce(&mut RenderContext),
) -> Bitmap {
    let mut ctx = RenderContext::new(to_u16(w), to_u16(h));
    ctx.set_paint(WHITE);
    draw(&mut ctx);
    finish(&mut ctx, resources, w, h, Kind::Mask)
}

/// An empty box: text no font has.
fn tofu(ctx: &mut RenderContext, w: u32, h: u32, m: Metrics) {
    let t = f64::from(m.underline_h);
    let pad = (f64::from(m.cell_w) / 6.0).round().max(1.0);
    let top = (f64::from(h) - f64::from(m.baseline)).max(pad);
    let r = Rect::new(pad, top / 2.0, f64::from(w) - pad, f64::from(m.baseline));
    ctx.set_stroke(Stroke::new(t));
    ctx.stroke_rect(&r.inset(-t / 2.0));
}

/// The pixels a stroke of `weight` covers across `size`: centred, whole.
fn stroke_span(size: u32, thickness: u32) -> (f64, f64) {
    let start = size.saturating_sub(thickness) / 2;
    (f64::from(start), f64::from(start + thickness))
}

fn draw_shape(ctx: &mut RenderContext, shape: Shape, w: u32, h: u32, m: Metrics) {
    let light = m.underline_h.max(1);
    let (fw, fh) = (f64::from(w), f64::from(h));
    match shape {
        Shape::Arms {
            up,
            right,
            down,
            left,
        } => arms(ctx, [up, right, down, left], (w, h), light),
        Shape::Arc { right, down } => arc(ctx, (right, down), (w, h), light),
        Shape::Diagonal { rising, falling } => {
            let t = f64::from(light);
            ctx.set_stroke(Stroke::new(t).with_caps(Cap::Square));
            // Past the corners, so neighbouring cells join.
            let (dx, dy) = (fw / fh * t, t);
            for (on, from, to) in [
                (rising, (-dx, fh + dy), (fw + dx, -dy)),
                (falling, (-dx, -dy), (fw + dx, fh + dy)),
            ] {
                if on {
                    let mut p = BezPath::new();
                    p.move_to(from);
                    p.line_to(to);
                    ctx.stroke_path(&p);
                }
            }
        }
        Shape::Block {
            x0,
            y0,
            x1,
            y1,
            alpha,
        } => {
            // Eighths of the cell, snapped to whole pixels.
            let px = |e: u8, size: f64| (size * f64::from(e) / 8.0).round();
            ctx.set_paint(AlphaColor::<Srgb>::from_rgba8(255, 255, 255, alpha));
            ctx.fill_rect(&Rect::new(px(x0, fw), px(y0, fh), px(x1, fw), px(y1, fh)));
        }
        Shape::Quadrants(bits) => {
            let (mx, my) = ((fw / 2.0).round(), (fh / 2.0).round());
            for (bit, r) in [
                (1, Rect::new(0.0, 0.0, mx, my)),
                (2, Rect::new(mx, 0.0, fw, my)),
                (4, Rect::new(0.0, my, mx, fh)),
                (8, Rect::new(mx, my, fw, fh)),
            ] {
                if bits & bit != 0 {
                    ctx.fill_rect(&r);
                }
            }
        }
        Shape::Triangle {
            pointing_right,
            solid,
        } => {
            let (back, tip) = if pointing_right { (0.0, fw) } else { (fw, 0.0) };
            let mut p = BezPath::new();
            p.move_to((back, 0.0));
            p.line_to((tip, fh / 2.0));
            p.line_to((back, fh));
            separator(ctx, p, solid, light);
        }
        Shape::HalfDisc {
            pointing_right,
            solid,
        } => {
            let (back, sx) = if pointing_right {
                (0.0, 1.0)
            } else {
                (fw, -1.0)
            };
            let (rx, ry) = (fw, fh / 2.0);
            let mut p = BezPath::new();
            p.move_to((back, 0.0));
            p.curve_to(
                (back + sx * rx * KAPPA, 0.0),
                (back + sx * rx, ry - ry * KAPPA),
                (back + sx * rx, ry),
            );
            p.curve_to(
                (back + sx * rx, ry + ry * KAPPA),
                (back + sx * rx * KAPPA, fh),
                (back, fh),
            );
            separator(ctx, p, solid, light);
        }
    }
}

/// A cubic's control distance for a quarter circle, as a share of its
/// radius.
const KAPPA: f64 = 0.552_284_75;

/// A Powerline separator: filled, or its outline.
fn separator(ctx: &mut RenderContext, mut path: BezPath, solid: bool, light: u32) {
    if solid {
        path.close_path();
        ctx.fill_path(&path);
    } else {
        ctx.set_stroke(Stroke::new(f64::from(light)));
        ctx.stroke_path(&path);
    }
}

/// Lines from the centre to the edges, `[up, right, down, left]` weights:
/// each arm reaches across the stroke it meets, so joins have no notch.
fn arms(ctx: &mut RenderContext, [up, right, down, left]: [u8; 4], (w, h): (u32, u32), light: u32) {
    let thickness = |weight: u8| if weight >= 2 { light * 2 } else { light };
    let (vx0, vx1) = stroke_span(w, thickness(up.max(down)));
    let (hy0, hy1) = stroke_span(h, thickness(left.max(right)));
    let (fw, fh) = (f64::from(w), f64::from(h));
    if up > 0 {
        let (x0, x1) = stroke_span(w, thickness(up));
        ctx.fill_rect(&Rect::new(x0, 0.0, x1, hy1));
    }
    if down > 0 {
        let (x0, x1) = stroke_span(w, thickness(down));
        ctx.fill_rect(&Rect::new(x0, hy0, x1, fh));
    }
    if left > 0 {
        let (y0, y1) = stroke_span(h, thickness(left));
        ctx.fill_rect(&Rect::new(0.0, y0, vx1, y1));
    }
    if right > 0 {
        let (y0, y1) = stroke_span(h, thickness(right));
        ctx.fill_rect(&Rect::new(vx0, y0, fw, y1));
    }
}

/// A rounded corner opening towards `right`/`down`, on the same centre
/// lines as the straight arms.
fn arc(ctx: &mut RenderContext, (right, down): (bool, bool), (w, h): (u32, u32), light: u32) {
    let (fw, fh) = (f64::from(w), f64::from(h));
    let (x0, x1) = stroke_span(w, light);
    let (y0, y1) = stroke_span(h, light);
    let (cx, cy) = (x0.midpoint(x1), y0.midpoint(y1));
    let r = (fw / 2.0).min(fh / 2.0);
    let (ex, ey) = (if right { fw } else { 0.0 }, if down { fh } else { 0.0 });
    let sx = if right { 1.0 } else { -1.0 };
    let sy = if down { 1.0 } else { -1.0 };
    let k = KAPPA * r;
    let mut path = BezPath::new();
    path.move_to((cx, ey));
    path.line_to((cx, cy + sy * r));
    path.curve_to(
        (cx, cy + sy * (r - k)),
        (cx + sx * (r - k), cy),
        (cx + sx * r, cy),
    );
    path.line_to((ex, cy));
    ctx.set_stroke(Stroke::new(f64::from(light)).with_caps(Cap::Butt));
    ctx.stroke_path(&path);
}

fn draw_line(ctx: &mut RenderContext, line: Line, w: u32, m: &Metrics) {
    let t = f64::from(m.underline_h);
    let fw = f64::from(w);
    let top = f64::from(m.underline_y);
    match line {
        Line::Curly => {
            // One wave per cell, its crests a stroke above and below.
            let mid = top + t / 2.0;
            let amp = t.max(1.0);
            let period = f64::from(m.cell_w);
            let mut p = BezPath::new();
            p.move_to((0.0, mid));
            let mut x = 0.0;
            while x < fw {
                let half = period / 2.0;
                p.quad_to((x + half / 2.0, mid - 2.0 * amp), (x + half, mid));
                p.quad_to((x + 1.5 * half, mid + 2.0 * amp), (x + period, mid));
                x += period;
            }
            ctx.set_stroke(Stroke::new(t));
            ctx.stroke_path(&p);
        }
        Line::Dotted => {
            let step = (t * 2.0).max(2.0);
            let mut x = 0.0;
            while x < fw {
                ctx.fill_rect(&Rect::new(x, top, (x + t).min(fw), top + t));
                x += step;
            }
        }
        Line::Dashed => {
            let dash = (f64::from(m.cell_w) / 2.0).round().max(1.0);
            let mut x = 0.0;
            while x < fw {
                ctx.fill_rect(&Rect::new(x, top, (x + dash).min(fw), top + t));
                x += dash * 2.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::Fonts;
    use crate::font::tests::{Nothing, bundled};

    fn fonts() -> Fonts {
        Fonts::new(&bundled(), Box::new(Nothing), 32).unwrap()
    }

    fn rows(b: &Bitmap) -> Vec<String> {
        b.pixels
            .chunks(b.w as usize)
            .map(|r| r.iter().map(|p| if *p > 127 { '#' } else { '.' }).collect())
            .collect()
    }

    #[test]
    fn a_letter_fills_its_cell_and_no_more() {
        let mut fonts = fonts();
        let mut raster = Raster::new();
        let a = raster.text(&mut fonts, "A", Slant::default(), 1);
        assert_eq!((a.w, a.h, a.kind), (19, 42, Kind::Mask));
        assert!(!a.is_blank());
        let bold = raster.text(
            &mut fonts,
            "A",
            Slant {
                bold: true,
                italic: false,
            },
            1,
        );
        let ink = |b: &Bitmap| b.pixels.iter().map(|p| u32::from(*p)).sum::<u32>();
        assert!(ink(&bold) > ink(&a) * 11 / 10, "bold is heavier");
        let italic = raster.text(
            &mut fonts,
            "l",
            Slant {
                bold: false,
                italic: true,
            },
            1,
        );
        assert_ne!(italic, raster.text(&mut fonts, "l", Slant::default(), 1));
    }

    #[test]
    fn box_lines_meet_their_neighbours() {
        let mut fonts = fonts();
        let mut raster = Raster::new();
        let m = fonts.metrics;
        let cross = raster.text(&mut fonts, "┼", Slant::default(), 1);
        let lines = rows(&cross);
        // The horizontal arm reaches both edges on the same rows as a plain
        // horizontal line, the vertical one both ends.
        let line = rows(&raster.text(&mut fonts, "─", Slant::default(), 1));
        let y = (m.cell_h.saturating_sub(m.underline_h) / 2) as usize;
        assert!(lines[y].chars().all(|c| c == '#'), "{lines:#?}");
        assert_eq!(lines[y], line[y]);
        assert!(lines.iter().all(|r| r.contains('#')));
        // A full block is every pixel.
        let full = raster.text(&mut fonts, "█", Slant::default(), 1);
        assert!(full.pixels.iter().all(|p| *p == 255));
        // A lower half block is the bottom half exactly.
        let half = rows(&raster.text(&mut fonts, "▄", Slant::default(), 1));
        assert!(half[..21].iter().all(|r| !r.contains('#')));
        assert!(half[21..].iter().all(|r| r.chars().all(|c| c == '#')));
    }

    #[test]
    fn a_powerline_arrow_spans_its_cell() {
        let mut fonts = fonts();
        let mut raster = Raster::new();
        let bitmap = raster.text(&mut fonts, "\u{e0b0}", Slant::default(), 1);
        let arrow = rows(&bitmap);
        let mid = arrow.len() / 2;
        assert!(arrow[mid].chars().all(|c| c == '#'), "{arrow:#?}");
        // Its back edge is inked top to bottom, meeting the cell behind it.
        let w = bitmap.w as usize;
        assert!(bitmap.pixels.chunks(w).all(|r| r[0] > 0), "{arrow:#?}");
    }

    #[test]
    fn a_symbol_is_centred_in_two_cells_and_text_no_font_has_is_a_box() {
        let mut fonts = fonts();
        let mut raster = Raster::new();
        let icon = raster.text(&mut fonts, "\u{f09b}", Slant::default(), 2);
        assert_eq!(icon.w, 38);
        let alpha: Vec<u8> = icon.pixels.clone();
        let ink = ink(&alpha, icon.w, icon.h).unwrap();
        let (left, right) = (ink.x0, f64::from(icon.w) - ink.x1);
        assert!((left - right).abs() <= 1.0, "{ink:?}");
        let tofu = raster.text(&mut fonts, "中", Slant::default(), 2);
        assert!(!tofu.is_blank());
    }

    #[test]
    fn an_overwide_glyph_is_shrunk_into_its_cell() {
        let mut fonts = fonts();
        let mut raster = Raster::new();
        // A whole word in one cell must be shrunk to fit it.
        let squeezed = raster.text(&mut fonts, "\u{f09b}\u{f09b}\u{f09b}", Slant::default(), 1);
        let ink = ink(&squeezed.pixels, squeezed.w, squeezed.h).unwrap();
        assert!(ink.x0 >= 0.0 && ink.x1 <= f64::from(squeezed.w));
        let (left, right) = (ink.x0, f64::from(squeezed.w) - ink.x1);
        assert!((left - right).abs() <= 1.0, "{ink:?}");
    }

    #[test]
    fn underline_styles_stay_in_the_cell() {
        let fonts = fonts();
        let mut raster = Raster::new();
        for line in [Line::Curly, Line::Dotted, Line::Dashed] {
            let b = raster.line(&fonts.metrics, line, 2);
            assert_eq!((b.w, b.h), (38, 42));
            assert!(!b.is_blank(), "{line:?}");
        }
    }
}
