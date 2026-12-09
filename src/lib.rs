//! Pure-Rust implementation of zstd. API-compatible with the `zstd` crate.
//!
//! This crate provides:
//!
//! * An encoder to compress data using zstd and send the output to another writer.
//! * A decoder to read input data from a reader and decompress it.
//! * Convenient functions for common tasks.

#![deny(missing_docs)]

mod error;
mod io_map;
pub use error::Error;

pub mod bulk;
pub mod decompress;
pub mod dict;
pub mod format;
pub mod stream;

pub use bulk::{
    Compressor, Decompressor, compress, compress_to_buffer, decompress, decompress_to_buffer,
};
pub use dict::{
    DecoderDictionary, EncoderDictionary, from_continuous, from_files, from_sample_iterator,
    from_samples,
};
pub use stream::{
    Decoder, Encoder, compress_file, compress_file_into, compress_sized, compress_sized_into,
    copy_decode, copy_encode, decode_all, decompressed_size, encode_all,
};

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
