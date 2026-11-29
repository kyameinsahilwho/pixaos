//! PixaKeystone core: pure, host-testable modules. Device I/O lives in the binary (src/app).
pub mod accel;
pub mod attitude;
pub mod filter;
pub mod geometry;
pub mod kv;
pub mod parse;
pub mod pipeline;
pub mod plan;
pub mod quad;
#[cfg(test)]
pub(crate) mod testsupport;
