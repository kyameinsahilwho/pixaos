//! Monotonic microsecond session clock shared by video, audio and control frames.

use std::sync::OnceLock;
use std::time::Instant;

static EPOCH: OnceLock<Instant> = OnceLock::new();

fn epoch() -> Instant {
    *EPOCH.get_or_init(Instant::now)
}

/// Microseconds since the first call to `now_us()` in this session.
pub fn now_us() -> i64 {
    epoch().elapsed().as_micros() as i64
}

/// Seconds since session epoch (for `[  3.012]` log prefixes).
pub fn elapsed_s() -> f64 {
    epoch().elapsed().as_secs_f64()
}
