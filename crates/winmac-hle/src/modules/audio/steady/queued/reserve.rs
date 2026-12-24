//! Buffer policy for the shared-mode PCM output. Time is supplied by the
//! worker. No locks, allocations, sample drops or rate changes here.
use std::time::{Duration, Instant};

// 48 kHz, 256 frames per packet. These are maximum fill levels, not a
// guarantee of available audio. Prime one packet below the current limit.
const BASE: u32 = 12;
const BOOST: u32 = 16;
const MAX: u32 = 18;
const QUIET: Duration = Duration::from_secs(15);
const DECAY: Duration = Duration::from_secs(3);

pub(crate) struct Reserve {
    packet: u32,
    ceiling: u32,
    target: u32,
    low: bool,
    empty: bool,
    decay_at: Instant,
}

impl Reserve {
    pub(crate) fn new(capacity: u32, packet: u32, now: Instant) -> Self {
        let ceiling = (capacity / packet).min(MAX);
        Self {
            packet,
            ceiling,
            target: BASE.min(ceiling),
            low: false,
            empty: false,
            decay_at: now + QUIET,
        }
    }

    pub(crate) fn limit(&self) -> u32 {
        self.target * self.packet
    }

    // Observe padding BEFORE the next write. Count a single depletion until
    // at least one device period has accumulated again. The caller continues
    // feeding the running client even when padding reaches zero.
    pub(crate) fn observe(&mut self, pad: u32, now: Instant) -> bool {
        let depleted = pad == 0 && !self.empty;
        if pad == 0 {
            self.empty = true;
        } else if pad >= 2 * self.packet {
            self.empty = false;
        }
        let base = BASE.min(self.ceiling);
        let low_mark = (base / 3) * self.packet;
        if pad <= low_mark {
            if depleted {
                self.target = self.ceiling;
            } else if !self.low {
                self.target = self
                    .ceiling
                    .min(if self.target >= BOOST { MAX } else { BOOST });
            }
            self.low = true;
            self.decay_at = now + QUIET;
        } else if pad >= self.limit().saturating_sub(3 * self.packet) {
            self.low = false;
            if now >= self.decay_at && self.target > base {
                self.target -= 1;
                self.decay_at = now + DECAY;
            }
        }
        depleted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boost_once_per_dip_and_decay_in_steps() {
        let t = Instant::now();
        let mut r = Reserve::new(4800, 256, t);
        assert_eq!(r.limit(), 3072);
        assert!(!r.observe(1024, t));
        assert!(!r.observe(512, t));
        assert_eq!(r.limit(), 4096);
        r.observe(3840, t);
        r.observe(768, t);
        assert_eq!(r.limit(), 4608);
        for (s, n) in [
            (14, 18),
            (15, 17),
            (16, 17),
            (18, 16),
            (21, 15),
            (24, 14),
            (27, 13),
            (30, 12),
            (35, 12),
        ] {
            r.observe(r.limit() - 256, t + Duration::from_secs(s));
            assert_eq!(r.limit(), n * 256);
        }
    }
    #[test]
    fn counts_episodes_and_extends_hold() {
        let t = Instant::now();
        let mut r = Reserve::new(4800, 256, t);
        assert!(r.observe(0, t));
        assert_eq!(r.limit(), 4608);
        assert!(!r.observe(256, t));
        assert!(!r.observe(0, t));
        assert!(!r.observe(512, t));
        assert!(r.observe(0, t + Duration::from_secs(14)));
        r.observe(4352, t + Duration::from_secs(16));
        assert_eq!(r.limit(), 4608);
    }
    #[test]
    fn honors_capacity_and_packet_alignment() {
        for c in [512, 768, 1543, 3072, 4000, 4608, 4800, 8192] {
            let t = Instant::now();
            let mut r = Reserve::new(c, 256, t);
            for pad in [0, 1024, 3072, 768, 256, 0] {
                r.observe(pad, t);
                assert!(r.limit() <= c && r.limit() <= 4608);
                assert_eq!(r.limit() % 256, 0);
            }
        }
    }
}
