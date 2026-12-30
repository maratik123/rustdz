//! Frame assembly: magic, header, block-level framing, checksum.
//!
//! Builds a single-segment frame when the content fits within the window
//! (C reference: `singleSegment = contentSizeFlag && windowSize >= pledgedSrcSize`)
//! and a multi-segment frame otherwise. The frame mirrors the C reference
//! `ZSTD_writeFrameHeader` / `ZSTD_compress_frameChunk` flow: the frame header
//! is written first (content size always known, no dictionary), blocks are
//! encoded in a loop that tracks savings, and a checksum is written at the end
//! of the frame when enabled.

use crate::cancel::NeverCancelled;
use crate::error::Error;
pub(crate) mod block_loop;
pub(crate) mod core;
pub(crate) mod settings;

pub(crate) use block_loop::init_frame_state;
#[cfg(test)]
pub(crate) use core::encode_frame_with_settings;
pub(crate) use core::{
    FrameCoreInput, JobBlocksInput, LoadChunkInput, encode_frame_into_out,
    encode_frame_with_settings_with_workspace, encode_job_blocks_into_out, encode_load_chunk,
    write_epilogue, write_frame_header_once,
};
pub use settings::FrameSettings;
pub(crate) use settings::{
    ResolveHeaderInitInput, dict_content_size, encode_frame_with_window, resolve_header_init,
};

/// Encodes `data` as a zstd frame.
///
/// `level` is passed to the core and derives match-finding parameters
/// (hash table bits, minimum match length). A level of 0 selects the default
/// (3).
///
/// Scaffold for the ported core tests — not a stable public API (Phase 3.2/3.3
/// will add the supported bulk/stream compression entry points).
///
/// # Errors
///
/// Returns an error if the level is outside the accepted range, or if block
/// building or header/checksum writing fails.
pub fn encode_frame(data: &[u8], with_checksum: bool, level: i32) -> Result<Vec<u8>, Error> {
    encode_frame_with_window(data, with_checksum, level, None, true, NeverCancelled)
}

#[cfg(test)]
mod tests;
