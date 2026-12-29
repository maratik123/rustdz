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
//! * `bulk` — one-shot compression and decompression ([`bulk::compress`],
//!   [`bulk::decompress`], `bulk::Compressor`, `bulk::Decompressor`).
//! * `compress` — frame-assembly internals, exposed for API parity; the
//!   supported entry points are the bulk/stream API above.
//! * `decompress` — frame decoding internals exposed for API parity; the
//!   high-level [`bulk`] entry points are the supported path.
//! * `dict` — dictionary API ([`EncoderDictionary`](dict::EncoderDictionary), [`DecoderDictionary`](dict::DecoderDictionary), and the `from_*` training functions). `as_cdict`/`as_ddict`/`from_cdict` are implemented as the `CDict`/`DDict` bridge.
//! * `error` — the public error type.
//! * `format` — Zstandard format parsing/writing (magic, header, content size,
//!   checksum); exposed as an adopted public API for API parity.
//! * `parallel` — block executor abstraction (feature-gated behind `parallel`)
//!   ([`BlockExecutor`](parallel::BlockExecutor), `SequentialExecutor`,
//!   `RayonExecutor`).
//! * `parameters` — parameter types for the stream `Encoder`/`Decoder`
//!   (`CParameter`/`DParameter`).
//! * `stream` — streaming encoder/decoder (`stream::Encoder`, `stream::Decoder`).
//!
//! # Zero-allocation API
//!
//! `bulk::Compressor` and `bulk::Decompressor` hold a reusable internal
//! workspace. The `*_into_vec` methods write into the caller-owned `Vec`
//! (reusing its capacity) and `*_to_slice` methods write into a caller slice
//! (returning `Error::DestinationTooSmall` when it cannot hold the result).
//! Both reuse the internal workspace, so repeated calls avoid fresh
//! allocation (except the final result buffer).
//!
//! # Window-size cap (RFC 9659)
//!
//! RFC 9659 §4 requires HTTP "zstd" content coders to support a `Window_Size` up
//! to and including 8 MB and forbids encoders from generating frames requiring
//! a larger window. rustdz does not enforce this cap by default (readers accept
//! larger windows; enforcement is the responsibility of consumers), so HTTP
//! consumers SHOULD enforce the 8 MB ceiling.
//!

#![deny(missing_docs)]

pub mod cancel;
mod common;
pub mod frame_toggles;

pub mod error;
pub mod write_buf;

pub mod bulk;
pub mod compress;
pub mod decompress;

pub mod dict;
pub mod format;
#[cfg(feature = "parallel")]
pub mod parallel;
pub mod parameters;
pub mod stream;
pub mod workspace;

pub use self::cancel::CancelFlag;
pub use self::error::Error;
#[cfg(feature = "async")]
pub use self::stream::async_io::{AsyncDecoder, AsyncEncoder};

pub use self::stream::{
    Decoder, Encoder, FinishError, compress_file, compress_file_into, compress_sized,
    compress_sized_into, copy_decode, copy_encode, decode_all, decompressed_size, encode_all,
};
pub use self::write_buf::{GrowableWriteBuf, WriteBuf};

/// Default compression level (`ZSTD_CLEVEL_DEFAULT` == 3).
pub const DEFAULT_COMPRESSION_LEVEL: i32 = 3;

/// The accepted range of compression levels (`ZSTD_minCLevel()`..=`ZSTD_maxCLevel()`).
#[must_use]
#[expect(
    clippy::cast_possible_wrap,
    reason = "BLOCKSIZE_MAX (1 << 17) fits in i32 by construction"
)]
pub const fn compression_level_range() -> std::ops::RangeInclusive<i32> {
    // ZSTD_minCLevel() = -ZSTD_TARGETLENGTH_MAX, ZSTD_TARGETLENGTH_MAX = ZSTD_BLOCKSIZE_MAX.
    -(compress::consts::BLOCKSIZE_MAX as i32)..=22
}

/// How large a buffer a compressed block might need, at worst.
///
/// Mirrors C `ZSTD_compressBound()`. If `size >= ZSTD_MAX_INPUT_SIZE` the
/// bound can not be computed; returns [`Error::InvalidArgument`] instead of
/// C's `ZSTD_error_srcSize_wrong` error code.
///
/// # Errors
///
/// Returns [`Error::InvalidArgument`] when `size >= ZSTD_MAX_INPUT_SIZE`.
pub const fn compress_bound(size: usize) -> Result<usize, Error> {
    #[cfg(target_pointer_width = "64")]
    const ZSTD_MAX_INPUT_SIZE: usize = 0xFF00_FF00_FF00_FF00;
    #[cfg(target_pointer_width = "32")]
    const ZSTD_MAX_INPUT_SIZE: usize = 0xFF00_FF00;
    if size >= ZSTD_MAX_INPUT_SIZE {
        return Err(Error::InvalidArgument(
            "input size exceeds ZSTD_MAX_INPUT_SIZE",
        ));
    }
    Ok(size
        + (size >> 8)
        + if size < (128 << 10) {
            ((128 << 10) - size) >> 11
        } else {
            0
        })
}

#[cfg(test)]
mod test_util;

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn level_range_bounds() {
        assert_eq!(compression_level_range(), -131_072..=22);
        assert!(compression_level_range().contains(&DEFAULT_COMPRESSION_LEVEL));
    }

    #[test]
    fn compress_bound_known_sizes() {
        assert_eq!(compress_bound(0).unwrap(), 64);
        assert_eq!(compress_bound(100).unwrap(), 163);
        assert_eq!(compress_bound(128 << 10).unwrap(), 131_072 + 512);
        assert_eq!(compress_bound(1 << 20).unwrap(), (1 << 20) + 4096);
    }

    #[test]
    fn compress_bound_over_max_input_size_errors() {
        let r = compress_bound(usize::MAX);
        assert_matches!(r, Err(Error::InvalidArgument(_)));
    }
}
