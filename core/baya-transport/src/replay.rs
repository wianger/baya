//! RFC 6479 64-packet sliding anti-replay window.

#[derive(Debug, Default, Clone)]
pub struct ReplayWindow {
    highest: u32,
    bitmap: u64,
    initialized: bool,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if `packet_num` is fresh and records it; `false` on duplicate or stale replay.
    pub fn accept(&mut self, packet_num: u32) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.highest = packet_num;
            self.bitmap = 1;
            return true;
        }
        if packet_num > self.highest {
            let shift = packet_num - self.highest;
            self.bitmap = if shift >= 64 {
                1
            } else {
                (self.bitmap << shift) | 1
            };
            self.highest = packet_num;
            return true;
        }
        let delta = self.highest - packet_num;
        if delta >= 64 {
            return false;
        }
        let bit = 1u64 << delta;
        if (self.bitmap & bit) != 0 {
            return false;
        }
        self.bitmap |= bit;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicates_and_stale_packets_while_allowing_reordering() {
        let mut win = ReplayWindow::new();
        assert!(win.accept(10));
        assert!(!win.accept(10));
        assert!(win.accept(12));
        assert!(win.accept(11)); // out-of-order within window
        assert!(!win.accept(11));
        assert!(win.accept(100));
        assert!(!win.accept(36)); // delta == 64 -> rejected
        assert!(win.accept(37)); // delta == 63 -> accepted
    }
}
