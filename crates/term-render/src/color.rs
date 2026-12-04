//! Colours: the theme the app gives, and how a cell's colours resolve
//! against it (xterm's 256-colour cube and grey ramp past the theme's 16).

use core_schema::term::{Color, Style};

/// An sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb(pub [u8; 3]);

/// What a screen is drawn in when its cells say "default".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Theme {
    pub fg: Rgb,
    pub bg: Rgb,
    pub cursor: Rgb,
    /// Text under a block cursor.
    pub cursor_text: Rgb,
    /// Behind text still being composed by the keyboard.
    pub preedit_bg: Rgb,
    /// Colours 0–15.
    pub palette: [Rgb; 16],
}

/// A colour with its opacity, as quads carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Rgba(pub [u8; 4]);

impl Rgba {
    pub(crate) fn opaque(c: Rgb) -> Self {
        Self([c.0[0], c.0[1], c.0[2], 255])
    }

    pub(crate) fn packed(self) -> u32 {
        u32::from_le_bytes(self.0)
    }
}

impl Theme {
    /// Colour `index` of the 256.
    #[must_use]
    pub fn indexed(&self, index: u8) -> Rgb {
        match index {
            0..=15 => self.palette[usize::from(index)],
            16..=231 => {
                let i = index - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Rgb([level(i / 36), level(i / 6 % 6), level(i % 6)])
            }
            232..=255 => {
                let v = 8 + (index - 232) * 10;
                Rgb([v, v, v])
            }
        }
    }

    fn resolve(&self, color: Color, default: Rgb) -> Rgb {
        match color {
            Color::Default => default,
            Color::Indexed(i) => self.indexed(i),
            Color::Rgb(rgb) => Rgb(rgb),
        }
    }

    /// A cell's text and background colours, inverse applied and faint
    /// text half transparent.
    pub(crate) fn cell(&self, style: &Style) -> (Rgba, Rgb) {
        let mut fg = self.resolve(style.fg, self.fg);
        let mut bg = self.resolve(style.bg, self.bg);
        if style.attrs & Style::INVERSE != 0 {
            std::mem::swap(&mut fg, &mut bg);
        }
        let alpha = if style.attrs & Style::FAINT != 0 {
            128
        } else {
            255
        };
        (Rgba([fg.0[0], fg.0[1], fg.0[2], alpha]), bg)
    }

    /// The colour of a cell's lines: its own, or its text's.
    pub(crate) fn underline(&self, style: &Style, text: Rgba) -> Rgba {
        match style.underline_color {
            Color::Default => text,
            other => {
                let c = self.resolve(other, self.fg);
                Rgba([c.0[0], c.0[1], c.0[2], text.0[3]])
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use core_schema::term::Underline;

    pub(crate) fn theme() -> Theme {
        let grey = |v| Rgb([v, v, v]);
        Theme {
            fg: grey(220),
            bg: grey(20),
            cursor: Rgb([255, 200, 0]),
            cursor_text: grey(20),
            preedit_bg: grey(60),
            palette: [
                grey(0),
                Rgb([205, 49, 49]),
                Rgb([13, 188, 121]),
                Rgb([229, 229, 16]),
                Rgb([36, 114, 200]),
                Rgb([188, 63, 188]),
                Rgb([17, 168, 205]),
                grey(229),
                grey(102),
                Rgb([241, 76, 76]),
                Rgb([35, 209, 139]),
                Rgb([245, 245, 67]),
                Rgb([59, 142, 234]),
                Rgb([214, 112, 214]),
                Rgb([41, 184, 219]),
                grey(255),
            ],
        }
    }

    #[test]
    fn the_256_colours_are_xterms() {
        let t = theme();
        assert_eq!(t.indexed(1), t.palette[1]);
        assert_eq!(t.indexed(16), Rgb([0, 0, 0]));
        assert_eq!(t.indexed(196), Rgb([255, 0, 0]));
        assert_eq!(t.indexed(231), Rgb([255, 255, 255]));
        assert_eq!(t.indexed(232), Rgb([8, 8, 8]));
        assert_eq!(t.indexed(255), Rgb([238, 238, 238]));
    }

    #[test]
    fn inverse_swaps_and_faint_fades() {
        let t = theme();
        let style = Style {
            fg: Color::Indexed(1),
            bg: Color::Default,
            underline_color: Color::Default,
            underline: Underline::None,
            attrs: Style::INVERSE | Style::FAINT,
        };
        let (fg, bg) = t.cell(&style);
        assert_eq!(fg, Rgba([20, 20, 20, 128]));
        assert_eq!(bg, t.palette[1]);
    }
}
