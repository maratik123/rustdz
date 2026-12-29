//! Pure-Rust implementation of zstd. API-compatible with the `zstd` crate.
//!
//! This crate is a drop-in re-export of the `rustdz` core crate: it carries
//! no logic of its own. It provides:
//!
//! * An encoder to compress data using zstd and send the output to another writer.
//! * A decoder to read input data from a reader and decompress it.
//! * Convenient functions for common tasks.
//!
//! # Public modules
//!
//! * `bulk` — one-shot compression and decompression.
//! * `dict` — dictionary API.
//! * `decompress` — bufferless decompression.
//! * `format` — Zstandard format parsing/writing.
//! * `parameters` — parameter types for the stream `Encoder`/`Decoder`.
//! * `parallel` — block executor abstraction (feature-gated behind `parallel`).
//! * `stream` — streaming encoder/decoder.
//! * `write_buf` — write-buffer traits.

#![deny(missing_docs)]

pub use rustdz::bulk;
pub use rustdz::dict;

/// Bufferless decompression.
#[expect(
    clippy::inline_modules,
    reason = "16.4 forwarding module stays inline in lib.rs; no wrapper file"
)]
pub mod decompress {
    pub use rustdz::decompress::buffered;
    pub use rustdz::decompress::incremental;
}
pub use rustdz::format;
#[cfg(feature = "parallel")]
pub use rustdz::parallel;
pub use rustdz::parameters;
pub use rustdz::stream;
#[cfg(feature = "async")]
pub use rustdz::stream::async_io::{AsyncDecoder, AsyncEncoder};
pub use rustdz::stream::{
    Decoder, Encoder, FinishError, compress_file, compress_file_into, compress_sized,
    compress_sized_into, copy_decode, copy_encode, decode_all, decompressed_size, encode_all,
};
pub use rustdz::write_buf;
pub use rustdz::write_buf::{GrowableWriteBuf, WriteBuf};
pub use rustdz::{
    CancelFlag, DEFAULT_COMPRESSION_LEVEL, Error, compress_bound, compression_level_range,
};
