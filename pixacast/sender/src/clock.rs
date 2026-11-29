//! One session-long sender clock (PROTOCOL.md section 9): QueryPerformanceCounter in microseconds.
//! WGC `SystemRelativeTime` and WASAPI `u64QPCPosition` are QPC in 100 ns units, and DXGI
//! `LastPresentTime` is raw QPC ticks, so every capture timestamp lands on this same timebase.

use std::sync::OnceLock;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

static FREQ: OnceLock<i64> = OnceLock::new();

pub fn qpc_freq() -> i64 {
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        f.max(1)
    })
}

/// Raw QPC ticks -> microseconds.
pub fn qpc_ticks_to_us(t: i64) -> i64 {
    (t as i128 * 1_000_000 / qpc_freq() as i128) as i64
}

/// 100 ns units (TimeSpan / u64QPCPosition) -> microseconds.
pub fn hns_to_us(t: i64) -> i64 {
    t / 10
}

pub fn now_us() -> i64 {
    let mut t = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
    }
    qpc_ticks_to_us(t)
}
