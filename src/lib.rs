//! Pure-Rust implementation of zstd. API-compatible with the `zstd` crate.
//!
//! This crate provides:
//!
//! * An encoder to compress data using zstd and send the output to another writer.
//! * A decoder to read input data from a reader and decompress it.
//! * Convenient functions for common tasks.
//!
//! # Public modules
//!
//! The following modules are part of the crate's adopted public API (they are
//! `pub` on purpose and will not be hidden):
//!
//! * `bulk` — one-shot decompression (`bulk::decompress`, `bulk::Decompressor`).
//! * `compress` — provisional frame-assembly scaffold ([`encode_frame`](crate::compress::encode_frame)); Phase 3.2/3.3 will add the supported bulk/stream compression entry points.
//! * `decompress` — frame decoding internals exposed for API parity; the
//!   high-level [`bulk`](crate::bulk) entry points are the supported path.
//! * `dict` — dictionary scaffolds (Phase 4).
//! * `error` — the public error type.
//! * `format` — Zstandard format parsing/writing (magic, header, content size,
//!   checksum); exposed as an adopted public API for API parity.
//! * `stream` — streaming decoder (`stream::read::Decoder`); writer-side
//!   scaffolds are Phase 3.
//!
//! # Window-size cap (RFC 9659)
//!
//! RFC 9659 §4 requires HTTP "zstd" content coders to support a `Window_Size` up
//! to and including 8 MB and forbids encoders from generating frames requiring
//! a larger window. rustdz does not enforce this cap by default (readers accept
//! larger windows; enforcement is a Phase 5 concern), but callers implementing
//! an HTTP zstd content coding SHOULD enforce the 8 MB ceiling.
//!
//! # Scaffolds
//!
//! [`compress_bound`](crate::compress_bound) and
//! [`compression_level_range`](crate::compression_level_range) are documented
//! scaffolds — not implemented yet (Phase 3). They are public for API parity
//! with `zstd` but must not be relied on until Phase 3 lands.

#![deny(missing_docs)]

pub mod error;
mod io_map;

pub mod bulk;
pub mod compress;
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
