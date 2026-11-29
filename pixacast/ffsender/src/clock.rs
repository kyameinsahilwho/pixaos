//! Session clock (PROTOCOL.md section 9): one monotonic QPC-based clock in microseconds.
//! Video and audio pts both live on it. WASAPI reports its capture instants as QPC
//! converted to 100 ns units, which `from_qpc_100ns` maps onto the same timeline.

use std::sync::OnceLock;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

struct Base {
    freq: i64,
    epoch_qpc: i64,
}

static BASE: OnceLock<Base> = OnceLock::new();

fn base() -> &'static Base {
    BASE.get_or_init(|| {
        let mut f = 0i64;
        let mut c = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
            let _ = QueryPerformanceCounter(&mut c);
        }
        Base { freq: f.max(1), epoch_qpc: c }
    })
}

fn qpc() -> i64 {
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    c
}

/// Microseconds since the session epoch (first call).
pub fn now_us() -> i64 {
    let b = base();
    ((qpc() - b.epoch_qpc) as i128 * 1_000_000 / b.freq as i128) as i64
}

/// Convert a WASAPI `pu64QPCPosition` (QPC expressed in 100 ns units) to session us.
pub fn from_qpc_100ns(v: u64) -> i64 {
    let b = base();
    let epoch_100ns = b.epoch_qpc as i128 * 10_000_000 / b.freq as i128;
    ((v as i128 - epoch_100ns) / 10) as i64
}

/// (QPC value at the session epoch, QPC frequency) - for external timing traces.
pub fn epoch() -> (i64, i64) {
    let b = base();
    (b.epoch_qpc, b.freq)
}
