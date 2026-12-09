//! Pure-Rust implementation of zstd. API-compatible with the `zstd` crate.
//!
//! This crate provides:
//!
//! * An encoder to compress data using zstd and send the output to another writer.
//! * A decoder to read input data from a reader and decompress it.
//! * Convenient functions for common tasks.

#![deny(missing_docs)]

pub mod error;
mod io_map;

pub mod bulk;
pub mod decompress;
pub mod dict;
pub mod format;
pub mod stream;

/// Default compression level.
pub const DEFAULT_COMPRESSION_LEVEL: i32 = 3;

/// The accepted range of compression levels.
///
/// Scaffold — not implemented yet; returns the zstd level range (1..=22)
/// without validation.
#[must_use]
pub const fn compression_level_range() -> std::ops::RangeInclusive<i32> {
    1..=22
}

/// How large a buffer a compressed block might need, at worst.
///
/// Scaffold — not implemented yet; a rough estimate. The exact formula
/// lands in Phase 3.
#[must_use]
pub const fn compress_bound(size: usize) -> usize {
    size + size / 100 + 64
}

#[cfg(test)]
mod test_util;
