//! Characters drawn by hand so they meet the cells around them: box lines
//! (light and heavy, U+2500–U+257F), block elements (U+2580–U+259F) and
//! the Powerline separators. Dashed and double box lines keep the font's
//! drawing: their joins are the font designer's to get right.

/// What a character looks like, in cell terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// Lines from the centre to each edge: 0 none, 1 light, 2 heavy.
    Arms {
        up: u8,
        right: u8,
        down: u8,
        left: u8,
    },
    /// A rounded corner opening towards `right`/`down`.
    Arc {
        right: bool,
        down: bool,
    },
    Diagonal {
        rising: bool,
        falling: bool,
    },
    /// A rectangle in eighths of the cell, at `alpha` coverage.
    Block {
        x0: u8,
        y0: u8,
        x1: u8,
        y1: u8,
        alpha: u8,
    },
    /// Quadrants: 1 upper left, 2 upper right, 4 lower left, 8 lower right.
    Quadrants(u8),
    Triangle {
        pointing_right: bool,
        solid: bool,
    },
    HalfDisc {
        pointing_right: bool,
        solid: bool,
    },
}

/// Arms of U+2500–U+254B as up, right, down, left; `None` for the dashed
/// lines the font draws.
const LINES: [Option<[u8; 4]>; 0x4C] = {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the table holds `None` for the dashes"
    )]
    const fn a(up: u8, right: u8, down: u8, left: u8) -> Option<[u8; 4]> {
        Some([up, right, down, left])
    }
    [
        a(0, 1, 0, 1),
        a(0, 2, 0, 2),
        a(1, 0, 1, 0),
        a(2, 0, 2, 0), // ─━│┃
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None, // dashes
        a(0, 1, 1, 0),
        a(0, 2, 1, 0),
        a(0, 1, 2, 0),
        a(0, 2, 2, 0), // ┌┍┎┏
        a(0, 0, 1, 1),
        a(0, 0, 1, 2),
        a(0, 0, 2, 1),
        a(0, 0, 2, 2), // ┐┑┒┓
        a(1, 1, 0, 0),
        a(1, 2, 0, 0),
        a(2, 1, 0, 0),
        a(2, 2, 0, 0), // └┕┖┗
        a(1, 0, 0, 1),
        a(1, 0, 0, 2),
        a(2, 0, 0, 1),
        a(2, 0, 0, 2), // ┘┙┚┛
        a(1, 1, 1, 0),
        a(1, 2, 1, 0),
        a(2, 1, 1, 0),
        a(1, 1, 2, 0), // ├┝┞┟
        a(2, 1, 2, 0),
        a(2, 2, 1, 0),
        a(1, 2, 2, 0),
        a(2, 2, 2, 0), // ┠┡┢┣
        a(1, 0, 1, 1),
        a(1, 0, 1, 2),
        a(2, 0, 1, 1),
        a(1, 0, 2, 1), // ┤┥┦┧
        a(2, 0, 2, 1),
        a(2, 0, 1, 2),
        a(1, 0, 2, 2),
        a(2, 0, 2, 2), // ┨┩┪┫
        a(0, 1, 1, 1),
        a(0, 1, 1, 2),
        a(0, 2, 1, 1),
        a(0, 2, 1, 2), // ┬┭┮┯
        a(0, 1, 2, 1),
        a(0, 1, 2, 2),
        a(0, 2, 2, 1),
        a(0, 2, 2, 2), // ┰┱┲┳
        a(1, 1, 0, 1),
        a(1, 1, 0, 2),
        a(1, 2, 0, 1),
        a(1, 2, 0, 2), // ┴┵┶┷
        a(2, 1, 0, 1),
        a(2, 1, 0, 2),
        a(2, 2, 0, 1),
        a(2, 2, 0, 2), // ┸┹┺┻
        a(1, 1, 1, 1),
        a(1, 1, 1, 2),
        a(1, 2, 1, 1),
        a(1, 2, 1, 2), // ┼┽┾┿
        a(2, 1, 1, 1),
        a(1, 1, 2, 1),
        a(2, 1, 2, 1),
        a(2, 1, 1, 2), // ╀╁╂╃
        a(2, 2, 1, 1),
        a(1, 1, 2, 2),
        a(1, 2, 2, 1),
        a(2, 2, 1, 2), // ╄╅╆╇
        a(1, 2, 2, 2),
        a(2, 1, 2, 2),
        a(2, 2, 2, 1),
        a(2, 2, 2, 2), // ╈╉╊╋
    ]
};

/// Arms of U+2574–U+257F: half lines and mixed weights.
const HALVES: [[u8; 4]; 12] = [
    [0, 0, 0, 1],
    [1, 0, 0, 0],
    [0, 1, 0, 0],
    [0, 0, 1, 0], // ╴╵╶╷
    [0, 0, 0, 2],
    [2, 0, 0, 0],
    [0, 2, 0, 0],
    [0, 0, 2, 0], // ╸╹╺╻
    [0, 2, 0, 1],
    [1, 0, 2, 0],
    [0, 1, 0, 2],
    [2, 0, 1, 0], // ╼╽╾╿
];

fn arms([up, right, down, left]: [u8; 4]) -> Shape {
    Shape::Arms {
        up,
        right,
        down,
        left,
    }
}

const fn block(x0: u8, y0: u8, x1: u8, y1: u8) -> Shape {
    Shape::Block {
        x0,
        y0,
        x1,
        y1,
        alpha: 255,
    }
}

/// `n` (0–8) as eighths.
fn eighths(n: u32) -> u8 {
    u8::try_from(n).unwrap_or(8)
}

/// How `c` is drawn by hand, if it is.
pub(crate) fn shape(c: char) -> Option<Shape> {
    let u = u32::from(c);
    Some(match u {
        0x2500..=0x254B => arms(LINES[(u - 0x2500) as usize]?),
        0x256D => Shape::Arc {
            right: true,
            down: true,
        },
        0x256E => Shape::Arc {
            right: false,
            down: true,
        },
        0x256F => Shape::Arc {
            right: false,
            down: false,
        },
        0x2570 => Shape::Arc {
            right: true,
            down: false,
        },
        0x2571 => Shape::Diagonal {
            rising: true,
            falling: false,
        },
        0x2572 => Shape::Diagonal {
            rising: false,
            falling: true,
        },
        0x2573 => Shape::Diagonal {
            rising: true,
            falling: true,
        },
        0x2574..=0x257F => arms(HALVES[(u - 0x2574) as usize]),
        0x2580 => block(0, 0, 8, 4),
        // ▁▂▃▄▅▆▇█: lower eighths.
        0x2581..=0x2588 => block(0, eighths(0x2588 - u), 8, 8),
        // ▉▊▋▌▍▎▏: left eighths, wide to narrow.
        0x2589..=0x258F => block(0, 0, eighths(0x2590 - u), 8),
        0x2590 => block(4, 0, 8, 8),
        0x2591..=0x2593 => Shape::Block {
            x0: 0,
            y0: 0,
            x1: 8,
            y1: 8,
            alpha: [64, 128, 191][(u - 0x2591) as usize],
        },
        0x2594 => block(0, 0, 8, 1),
        0x2595 => block(7, 0, 8, 8),
        // ▖▗▘▙▚▛▜▝▞▟
        0x2596..=0x259F => Shape::Quadrants(
            [
                4,
                8,
                1,
                1 | 4 | 8,
                1 | 8,
                1 | 2 | 4,
                1 | 2 | 8,
                2,
                2 | 4,
                2 | 4 | 8,
            ][(u - 0x2596) as usize],
        ),
        0xE0B0 => Shape::Triangle {
            pointing_right: true,
            solid: true,
        },
        0xE0B1 => Shape::Triangle {
            pointing_right: true,
            solid: false,
        },
        0xE0B2 => Shape::Triangle {
            pointing_right: false,
            solid: true,
        },
        0xE0B3 => Shape::Triangle {
            pointing_right: false,
            solid: false,
        },
        0xE0B4 => Shape::HalfDisc {
            pointing_right: true,
            solid: true,
        },
        0xE0B5 => Shape::HalfDisc {
            pointing_right: true,
            solid: false,
        },
        0xE0B6 => Shape::HalfDisc {
            pointing_right: false,
            solid: true,
        },
        0xE0B7 => Shape::HalfDisc {
            pointing_right: false,
            solid: false,
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_read_as_the_characters_look() {
        assert_eq!(shape('─'), Some(arms([0, 1, 0, 1])));
        assert_eq!(shape('┏'), Some(arms([0, 2, 2, 0])));
        assert_eq!(shape('╋'), Some(arms([2, 2, 2, 2])));
        assert_eq!(shape('┄'), None, "dashes are the font's");
        assert_eq!(shape('═'), None, "double lines are the font's");
        assert_eq!(shape('╿'), Some(arms([2, 0, 1, 0])));
        assert_eq!(shape('▁'), Some(block(0, 7, 8, 8)));
        assert_eq!(shape('█'), Some(block(0, 0, 8, 8)));
        assert_eq!(shape('▉'), Some(block(0, 0, 7, 8)));
        assert_eq!(shape('▏'), Some(block(0, 0, 1, 8)));
        assert_eq!(shape('▟'), Some(Shape::Quadrants(2 | 4 | 8)));
        assert_eq!(shape('a'), None);
    }
}
