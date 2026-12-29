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
//!
//! # C-API wrappers
//!
//! `CCtx`, `DCtx`, `DStream`, `compress_stream2` (via `CCtx`), `get_parameter` /
//! `set_parameter`, `estimate_*` and `sizeof_*` are re-exported from
//! `zstd_c_compat`. The `CCtx` deviation is preserved, not hidden by the
//! re-export: `CCtx` requires `C: CancelCheck + Clone` and leaks one
//! `FrameSettings` per lazy rebuild via `Box::leak`, because
//! `IncrementalCompressor` borrows settings for `'a` and a stored settings
//! field cannot be borrowed by an inner stored in the same struct without
//! `unsafe` (see `crates/c-compat/src/lib.rs` header). `estimate_*_usingCParams`
//! is not exposed separately — see the same header for why the level-based
//! `estimate_*` already cover it.
//! `compress_bound` and `Error` are re-exported from `rustdz` directly
//! (identical to the `zstd_c_compat` wrappers).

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
pub use rustdz::compress::incremental::IncrementalCompressor;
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
pub use zstd_c_compat::{
    BlockSummary, BufferedFeed, CCtx, CParameter, CancelCheck, DCtx, DParameter, DStream,
    DictState, EndDirective, ExternalCompressParams, ExternalSequence, IncrementalResult,
    NeverCancelled, RepStartType, SeqStore, Stage, compress_sequences,
    compress_sequences_and_literals, convert_block_sequences, cstream_in_size, cstream_out_size,
    dstream_in_size, dstream_out_size, estimate_cctx_size, estimate_cstream_size,
    estimate_dctx_size, estimate_dstream_size, estimate_dstream_size_from_frame,
    finalize_dictionary, gen_random_dict, get1_block_summary,
};
