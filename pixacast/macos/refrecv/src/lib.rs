//! PixaCast v1 protocol library (std only). Shared by the reference receiver,
//! the test sender and (later) the real Rust sender. Spec: ../PROTOCOL.md

pub mod annexb;
pub mod json;
pub mod proto;
pub mod sync;
pub mod validate;
pub mod wav;

use std::sync::OnceLock;
use std::time::Instant;

static EPOCH: OnceLock<Instant> = OnceLock::new();

/// Monotonic microseconds since first call (QPC-backed on Windows).
pub fn mono_us() -> i64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as i64
}

/// Random-ish 128-bit hex id (no external crates): hashes time, pid and an address.
pub fn random_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}
