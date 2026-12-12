//! Where the grid sits in the view (design §9, viewport): a host grid too
//! wide for the phone is drawn at the font size that fits its width;
//! pinching scales the picture live and, let go, draws the glyphs again at
//! the new size (vector zoom); the view follows the cursor when it moves
//! out of sight.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "font sizes: pixel sizes and positions stay far below 2^23, rounded on purpose"
)]

/// The view's own state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    /// How far the person zoomed in, on top of the fitting size.
    pub(crate) zoom: f32,
    /// The grid's left edge in the view, in pixels (zero or negative). Up
    /// and down is [`crate::scroll`]'s.
    pub(crate) x: f32,
    /// A pinch under way: its scale and where the fingers are.
    pub(crate) pinch: Option<(f32, f32, f32)>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            x: 0.0,
            pinch: None,
        }
    }
}

/// The largest zoom: three times the person's font size.
pub(crate) const MAX_ZOOM_OF_BASE: f32 = 3.0;
/// The smallest font drawn, in pixels per em.
pub(crate) const MIN_PX: u32 = 4;

/// The font size a grid of `cols` cells is drawn at in a view `width`
/// pixels wide: the person's `base`, or smaller so it fits; then zoomed.
pub(crate) fn font_px(
    base: u32,
    cols: u16,
    width: u32,
    zoom: f32,
    cell_w: impl Fn(u32) -> u32,
) -> u32 {
    let fits = |px: u32| u32::from(cols) * cell_w(px) <= width;
    let fitting = if fits(base) {
        base
    } else {
        // The largest size that fits, by bisection: cell widths only grow
        // with the size.
        let (mut lo, mut hi) = (MIN_PX, base);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if fits(mid) { lo = mid } else { hi = mid - 1 }
        }
        lo
    };
    let most = (base as f32 * MAX_ZOOM_OF_BASE).round() as u32;
    ((fitting as f32 * zoom).round() as u32).clamp(fitting, most.max(fitting))
}

/// `offset` kept so a grid `grid` pixels long never leaves a gap in a view
/// `view` pixels long, and starts at the edge when it is shorter.
pub(crate) fn clamp(offset: f32, grid: f32, view: f32) -> f32 {
    if grid <= view {
        0.0
    } else {
        offset.clamp(view - grid, 0.0)
    }
}

/// `offset` moved the least so `start..end` (grid pixels) is in a view
/// `view` pixels long.
pub(crate) fn reveal(offset: f32, start: f32, end: f32, view: f32) -> f32 {
    if start + offset < 0.0 {
        -start
    } else if end + offset > view {
        view - end
    } else {
        offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `JetBrains Mono`: 0.6 em, rounded.
    fn cell_w(px: u32) -> u32 {
        ((px as f32 * 0.6).round() as u32).max(1)
    }

    #[test]
    fn a_grid_that_fits_keeps_the_persons_size_and_one_too_wide_shrinks_to_fit() {
        assert_eq!(font_px(30, 40, 1080, 1.0, cell_w), 30);
        // 200 columns in 1080 pixels: 5-pixel cells at most, so 9 px.
        let px = font_px(30, 200, 1080, 1.0, cell_w);
        assert_eq!(px, 9);
        assert!(200 * cell_w(px) <= 1080 && 200 * cell_w(px + 1) > 1080);
        // Zoomed in, but never past three times the person's size.
        assert_eq!(font_px(30, 200, 1080, 2.0, cell_w), 18);
        assert_eq!(font_px(30, 200, 1080, 50.0, cell_w), 90);
        // Never below the size that fits.
        assert_eq!(font_px(30, 200, 1080, 0.5, cell_w), 9);
        assert_eq!(font_px(30, 1000, 100, 1.0, cell_w), MIN_PX);
    }

    #[test]
    fn panning_stops_at_the_edges_and_follows_the_cursor() {
        assert_eq!(clamp(-50.0, 100.0, 200.0), 0.0);
        assert_eq!(clamp(-500.0, 1000.0, 200.0), -500.0);
        assert_eq!(clamp(-900.0, 1000.0, 200.0), -800.0);
        assert_eq!(clamp(10.0, 1000.0, 200.0), 0.0);
        // The cursor right of the view: the view moves just enough.
        assert_eq!(reveal(0.0, 300.0, 320.0, 200.0), -120.0);
        // Left of it.
        assert_eq!(reveal(-500.0, 100.0, 120.0, 200.0), -100.0);
        // In it: nothing moves.
        assert_eq!(reveal(-100.0, 150.0, 170.0, 200.0), -100.0);
    }
}
