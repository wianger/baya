//! BBRv2-style BDP congestion control and RFC 8899 PLPMTUD probe ladder.

pub const DEFAULT_MIN_CWND: u32 = 32 * 1024;
pub const DEFAULT_MAX_CWND: u32 = 4 * 1024 * 1024;
pub const DEFAULT_INIT_CWND: u32 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct CongestionWindow {
    minimum: u32,
    maximum: u32,
    cwnd: u32,
    ssthresh: u32,
    min_rtt_ms: u32,
    max_bw_bps: f64,
    window_bytes: u64,
    window_start_ms: u64,
}

impl Default for CongestionWindow {
    fn default() -> Self {
        Self::new(DEFAULT_INIT_CWND, DEFAULT_MIN_CWND, DEFAULT_MAX_CWND)
    }
}

impl CongestionWindow {
    pub fn new(initial: u32, minimum: u32, maximum: u32) -> Self {
        let clamped = initial.clamp(minimum, maximum);
        Self {
            minimum,
            maximum,
            cwnd: clamped,
            ssthresh: maximum,
            min_rtt_ms: u32::MAX,
            max_bw_bps: 0.0,
            window_bytes: 0,
            window_start_ms: 0,
        }
    }

    pub fn bytes(&self) -> u32 {
        self.cwnd
    }

    pub fn pacing_rate_bytes_per_sec(&self) -> u32 {
        if self.max_bw_bps > 0.0 {
            ((self.max_bw_bps * 1.25).round() as u32).max(256 * 1024)
        } else {
            let rtt = if self.min_rtt_ms == u32::MAX {
                40
            } else {
                self.min_rtt_ms.max(4)
            };
            let est = ((self.cwnd as f64) / (rtt as f64 / 1000.0)).round() as u32;
            est.max(256 * 1024)
        }
    }

    pub fn on_ack(&mut self, acked_bytes: u32, rtt_ms: u32, now_ms: u64) {
        if rtt_ms > 0 && rtt_ms < self.min_rtt_ms {
            self.min_rtt_ms = rtt_ms;
        }
        if self.window_start_ms == 0 {
            self.window_start_ms = now_ms;
        }
        self.window_bytes = self.window_bytes.saturating_add(acked_bytes as u64);
        let elapsed = now_ms.saturating_sub(self.window_start_ms);
        if elapsed >= 150 {
            let sample_bps = (self.window_bytes as f64 * 1000.0) / (elapsed as f64);
            if sample_bps > self.max_bw_bps {
                self.max_bw_bps = sample_bps;
            } else {
                self.max_bw_bps = self.max_bw_bps * 0.92 + sample_bps * 0.08;
            }
            self.window_bytes = 0;
            self.window_start_ms = now_ms;
        }

        if self.cwnd < self.ssthresh {
            self.cwnd = self.cwnd.saturating_add(acked_bytes).min(self.maximum);
        } else {
            let inc = (((acked_bytes as u64) * 1400) / (self.cwnd.max(1) as u64)).max(1) as u32;
            self.cwnd = self.cwnd.saturating_add(inc).min(self.maximum);
        }

        if self.max_bw_bps > 0.0 && self.min_rtt_ms < u32::MAX {
            let bdp =
                (self.max_bw_bps * (self.min_rtt_ms.max(2) as f64 / 1000.0) * 2.0).round() as u32;
            let target = bdp.clamp(self.minimum, self.maximum);
            if target > self.cwnd {
                self.cwnd = ((self.cwnd as u64 * 3 + target as u64) / 4) as u32;
            }
        }
    }

    pub fn on_loss(&mut self) {
        let reduced = ((self.cwnd as u64 * 85) / 100) as u32;
        self.ssthresh = reduced.clamp(self.minimum, self.maximum);
        self.cwnd = self.ssthresh;
    }

    pub fn on_timeout(&mut self) {
        self.ssthresh = (self.cwnd / 2).clamp(self.minimum, self.maximum);
        self.cwnd = self.minimum;
    }
}

/// RFC 8899 PLPMTUD probe ladder (`1200 -> 1350 -> 1440` bytes).
#[derive(Debug, Clone)]
pub struct MtuProbe {
    index: usize,
    probing_index: Option<usize>,
    consecutive_losses: u32,
}

impl Default for MtuProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl MtuProbe {
    const LADDER: [u16; 3] = [1200, 1350, 1440];

    pub fn new() -> Self {
        Self {
            index: 0,
            probing_index: None,
            consecutive_losses: 0,
        }
    }

    pub fn mtu(&self) -> u16 {
        Self::LADDER[self.index]
    }

    pub fn max_payload(&self) -> u16 {
        self.mtu().saturating_sub(32)
    }

    pub fn next_probe_mtu(&mut self) -> Option<u16> {
        if self.index + 1 >= Self::LADDER.len() {
            return None;
        }
        self.probing_index = Some(self.index + 1);
        Some(Self::LADDER[self.index + 1])
    }

    pub fn on_probe_acked(&mut self) {
        if let Some(next) = self.probing_index {
            if next > self.index {
                self.index = next;
            }
        }
        self.probing_index = None;
        self.consecutive_losses = 0;
    }

    pub fn on_loss(&mut self) {
        self.probing_index = None;
        self.consecutive_losses = self.consecutive_losses.saturating_add(1);
        if self.consecutive_losses >= 3 && self.index > 0 {
            self.index = 0;
            self.consecutive_losses = 0;
        }
    }

    pub fn reset(&mut self) {
        self.index = 0;
        self.probing_index = None;
        self.consecutive_losses = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bbr_grows_on_acks_and_reduces_gently_on_loss() {
        let mut cwnd = CongestionWindow::default();
        let start = cwnd.bytes();
        cwnd.on_ack(64 * 1024, 30, 1000);
        cwnd.on_ack(256 * 1024, 30, 1200);
        assert!(cwnd.bytes() > start);
        assert!(cwnd.pacing_rate_bytes_per_sec() >= 256 * 1024);
        let before = cwnd.bytes();
        cwnd.on_loss();
        assert_eq!(cwnd.bytes(), ((before as u64 * 85) / 100) as u32);
    }

    #[test]
    fn plpmtud_climbs_ladder_and_resets() {
        let mut mtu = MtuProbe::new();
        assert_eq!(mtu.mtu(), 1200);
        assert_eq!(mtu.next_probe_mtu(), Some(1350));
        mtu.on_probe_acked();
        assert_eq!(mtu.mtu(), 1350);
        assert_eq!(mtu.next_probe_mtu(), Some(1440));
        mtu.on_probe_acked();
        assert_eq!(mtu.mtu(), 1440);
        assert_eq!(mtu.next_probe_mtu(), None);
        mtu.reset();
        assert_eq!(mtu.mtu(), 1200);
    }
}
