//! Where the view is, up and down (design §9, scrollback): one column of
//! rows, history from its first kept row and then the screen, of which the
//! view shows a window whose top is a fractional row number. A scroll is
//! answered at once with what it moved, so the platform's fling decides
//! when to stop at an edge; the rest is the caller's (on the alternate
//! screen, the program's).
//!
//! - `top: None` keeps the screen's last row at the view's bottom: new
//!   output is followed.
//! - Otherwise the view stays on the same rows while output goes on, and
//!   reaching the bottom follows again.
//! - On the alternate screen there is no history to scroll: only a screen
//!   taller than the view moves.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "row numbers as pixels: far below 2^52, and rounding is meant"
)]

/// What the last frame drew from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Bounds {
    pub(crate) generation: u64,
    /// History's first kept row.
    pub(crate) first: u64,
    /// The screen's top row.
    pub(crate) screen: u64,
    pub(crate) rows: u16,
    pub(crate) cell_h: f64,
    pub(crate) view_h: f64,
    /// The alternate screen is shown.
    pub(crate) alt: bool,
}

/// Where the view's top edge is held.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Top {
    /// Following the screen's bottom.
    #[default]
    Bottom,
    /// Rows below the screen's first, where the cursor was revealed: it
    /// moves with the screen as output scrolls it.
    Screen(f64),
    /// A row, numbered as history is, where the person put it: output
    /// does not move it.
    Row(f64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Vertical {
    pub(crate) top: Top,
    pub(crate) bounds: Bounds,
}

impl Vertical {
    /// The view's height in rows.
    fn view_rows(&self) -> f64 {
        self.bounds.view_h / self.bounds.cell_h.max(1.0)
    }

    /// The first row the view may show.
    pub(crate) fn start(&self) -> f64 {
        let b = self.bounds;
        (if b.alt {
            b.screen
        } else {
            b.first.min(b.screen)
        }) as f64
    }

    /// Past the screen's last row.
    pub(crate) fn end(&self) -> f64 {
        (self.bounds.screen + u64::from(self.bounds.rows)) as f64
    }

    /// Where the top is when following.
    fn bottom(&self) -> f64 {
        (self.end() - self.view_rows()).max(self.start())
    }

    /// The row at the view's top now.
    pub(crate) fn at(&self) -> f64 {
        let at = match self.top {
            Top::Bottom => return self.bottom(),
            Top::Screen(rows) => self.bounds.screen as f64 + rows,
            Top::Row(row) => row,
        };
        at.clamp(self.start(), self.bottom())
    }

    /// Puts the top at row `at`, as the person did; at the bottom it
    /// follows again.
    pub(crate) fn set(&mut self, at: f64) {
        let bottom = self.bottom();
        let at = at.clamp(self.start(), bottom);
        self.top = if at < bottom - 1e-6 {
            Top::Row(at)
        } else {
            Top::Bottom
        };
    }

    /// Puts the top at row `at` for the cursor: held on the screen.
    fn hold(&mut self, at: f64) {
        let bottom = self.bottom();
        let at = at.clamp(self.start(), bottom);
        self.top = if at < bottom - 1e-6 {
            Top::Screen(at - self.bounds.screen as f64)
        } else {
            Top::Bottom
        };
    }

    /// Follows the bottom again; whether it did not already.
    pub(crate) fn follow(&mut self) -> bool {
        std::mem::take(&mut self.top) != Top::Bottom
    }

    /// Moves the rows down by `px` (toward older ones): what it moved,
    /// exactly `px` unless an end stopped it.
    pub(crate) fn scroll(&mut self, px: f64) -> f64 {
        if self.bounds.cell_h <= 0.0 {
            return 0.0;
        }
        let before = self.at();
        let wanted = before - px / self.bounds.cell_h;
        let stopped = wanted < self.start() || wanted > self.bottom();
        self.set(wanted);
        if stopped {
            (before - self.at()) * self.bounds.cell_h
        } else {
            px
        }
    }

    /// Takes in what a new frame draws from. Rows renumbered (another
    /// generation) follow the screen again.
    pub(crate) fn update(&mut self, bounds: Bounds) {
        if bounds.generation != self.bounds.generation || bounds.alt != self.bounds.alt {
            self.top = Top::Bottom;
        }
        self.bounds = bounds;
        match self.top {
            Top::Bottom => {}
            Top::Screen(_) => self.hold(self.at()),
            Top::Row(row) => self.set(row),
        }
    }

    /// Moves the least so screen row `row` is in view, unless the person
    /// is reading history.
    pub(crate) fn reveal(&mut self, row: u16) {
        let at = self.at();
        if at + 1.0 < self.bounds.screen as f64 {
            return;
        }
        let row = (self.bounds.screen + u64::from(row)) as f64;
        if row < at {
            self.hold(row);
        } else if row + 1.0 > at + self.view_rows() {
            self.hold(row + 1.0 - self.view_rows());
        }
    }

    /// The rows in view, whole: what to have at hand.
    pub(crate) fn shown(&self) -> (u64, u64) {
        let at = self.at();
        (at.floor() as u64, (at + self.view_rows()).ceil() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(first: u64, screen: u64, alt: bool) -> Bounds {
        Bounds {
            generation: 1,
            first,
            screen,
            rows: 10,
            cell_h: 20.0,
            view_h: 200.0,
            alt,
        }
    }

    #[test]
    fn scrolling_stops_at_both_ends_and_says_how_far_it_went() {
        let mut v = Vertical::default();
        v.update(bounds(0, 100, false));
        assert_eq!(v.at(), 100.0);
        assert_eq!(v.scroll(50.0), 50.0);
        assert_eq!(v.at(), 97.5);
        // Only 97.5 rows are left above.
        assert_eq!(v.scroll(10_000.0), 97.5 * 20.0);
        assert_eq!(v.at(), 0.0);
        assert_eq!(v.scroll(-3000.0), -2000.0);
        assert_eq!(v.top, Top::Bottom, "back at the bottom, it follows");
        assert_eq!(v.scroll(-10.0), 0.0);
    }

    #[test]
    fn a_scroll_that_nothing_stops_moves_exactly_as_far_as_asked() {
        let mut v = Vertical::default();
        v.update(Bounds {
            cell_h: 37.0,
            ..bounds(0, 100, false)
        });
        for px in [7.0, 0.1, 13.3, -5.0, 1.0 / 3.0] {
            assert_eq!(v.scroll(px), px);
        }
    }

    #[test]
    fn output_moves_nothing_while_history_is_read() {
        let mut v = Vertical::default();
        v.update(bounds(0, 100, false));
        v.scroll(400.0);
        assert_eq!(v.at(), 80.0);
        v.update(bounds(0, 130, false));
        assert_eq!(v.at(), 80.0);
        // Pruned past the view: it sits on the first row kept.
        v.update(bounds(90, 130, false));
        assert_eq!(v.at(), 90.0);
        // Renumbered: following again.
        v.update(Bounds {
            generation: 2,
            ..bounds(0, 50, false)
        });
        assert_eq!(v.top, Top::Bottom);
    }

    #[test]
    fn the_alternate_screen_has_no_history_to_scroll() {
        let mut v = Vertical::default();
        v.update(bounds(0, 100, true));
        assert_eq!(v.scroll(40.0), 0.0);
        // A zoomed screen taller than the view still moves.
        v.update(Bounds {
            view_h: 100.0,
            ..bounds(0, 100, true)
        });
        assert_eq!(v.at(), 105.0);
        assert_eq!(v.scroll(40.0), 40.0);
        assert_eq!(v.scroll(400.0), 60.0);
    }

    #[test]
    fn the_cursor_is_followed_on_the_screen_but_not_in_history() {
        let mut v = Vertical::default();
        v.update(Bounds {
            view_h: 100.0,
            ..bounds(0, 100, false)
        });
        assert_eq!(v.at(), 105.0);
        v.reveal(0);
        assert_eq!(v.at(), 100.0);
        v.reveal(9);
        assert_eq!(v.at(), 105.0);
        v.scroll(1000.0);
        v.reveal(0);
        assert_eq!(v.at(), 55.0);
        assert_eq!(v.shown(), (55, 60));
    }

    #[test]
    fn a_cursor_revealed_on_the_screen_stays_followed_as_output_scrolls() {
        let mut v = Vertical::default();
        let small = |screen| Bounds {
            view_h: 60.0,
            ..bounds(0, screen, false)
        };
        v.update(small(100));
        v.reveal(0);
        assert_eq!(v.at(), 100.0);
        // Three lines at once push the screen down: the view goes with it,
        // and the cursor is still followed.
        v.update(small(103));
        assert_eq!(v.at(), 103.0);
        v.reveal(2);
        assert_eq!(v.at(), 103.0);
        // Whereas a row the person scrolled to stays put.
        v.scroll(200.0);
        let read = v.at();
        v.update(small(110));
        assert_eq!(v.at(), read);
    }
}
