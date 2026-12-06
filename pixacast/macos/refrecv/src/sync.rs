//! Receiver timing model from PROTOCOL.md section 8: base offset estimator and playout clock.

use std::collections::VecDeque;

/// base = min(arrival_us - pts_us) over a sliding window (default 10 s), bucketed per second.
pub struct BaseOffset {
    buckets: VecDeque<(i64, i64)>,
    window_s: i64,
}

impl BaseOffset {
    pub fn new(window_s: i64) -> Self {
        BaseOffset { buckets: VecDeque::new(), window_s: window_s.max(1) }
    }
    pub fn reset(&mut self) {
        self.buckets.clear();
    }
    pub fn observe(&mut self, arrival_us: i64, pts_us: i64) {
        let off = arrival_us - pts_us;
        let b = arrival_us.div_euclid(1_000_000);
        match self.buckets.back_mut() {
            Some((lb, m)) if *lb == b => {
                if off < *m {
                    *m = off
                }
            }
            _ => self.buckets.push_back((b, off)),
        }
        while let Some(&(fb, _)) = self.buckets.front() {
            if b - fb >= self.window_s {
                self.buckets.pop_front();
            } else {
                break;
            }
        }
    }
    pub fn base(&self) -> Option<i64> {
        self.buckets.iter().map(|&(_, m)| m).min()
    }
}

/// Playout position (sender-clock pts that should be on screen / in the speaker now)
/// for a receiver with jitter target `jitter_us`: `now - base - J`.
pub fn playout_pts(now_us: i64, base: i64, jitter_us: i64) -> i64 {
    now_us - base - jitter_us
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base_is_window_min() {
        let mut b = BaseOffset::new(3);
        b.observe(1_000_000, 0); // off 1.0 s
        b.observe(1_500_000, 600_000); // off 0.9 s
        b.observe(2_100_000, 1_000_000); // off 1.1 s
        assert_eq!(b.base(), Some(900_000));
        // 4 s later, the 0.9 s sample has aged out of the 3 s window
        b.observe(5_000_000, 3_800_000); // off 1.2 s
        assert_eq!(b.base(), Some(1_200_000));
        assert_eq!(playout_pts(5_000_000, 1_200_000, 150_000), 3_650_000);
        b.reset();
        assert_eq!(b.base(), None);
    }
}
