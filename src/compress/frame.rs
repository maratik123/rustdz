//! Frame assembly: magic, header, block-level framing, checksum.
//!
//! Builds a single-segment frame when the content fits within the window
//! (C reference: `singleSegment = contentSizeFlag && windowSize >= pledgedSrcSize`)
//! and a multi-segment frame otherwise. The frame mirrors the C reference
//! `ZSTD_writeFrameHeader` / `ZSTD_compress_frameChunk` flow: the frame header
//! is written first (content size always known, no dictionary), blocks are
//! encoded in a loop that tracks savings, and a checksum is written at the end
//! of the frame when enabled.

use crate::error::Error;
use crate::format::checksum::{checksum, write_checksum};
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::write_magic;

use super::block::{encode_block, encode_raw_block, max_block_size};
use super::params::params_for_level_with_window;

/// Maximum regenerated size of a single block (C reference: `ZSTD_MAX_BLOCK_SIZE`).
const MAX_FULL_BLOCK: usize = 131_072;

/// Savings threshold below which the C reference refuses to pre-split a block
/// (conservative: only full 128 KiB blocks are used).
const MIN_SAVINGS_FOR_SPLIT: isize = 3;

/// Picks the size of the next block (C reference: `ZSTD_optimalBlockSize`).
///
/// Blocks smaller than 128 KiB are never split, and splitting is only attempted
/// once savings >= 3. The port does not implement the `ZSTD_splitBlock`
/// pre-splitter (no preSplit module yet), so once the savings threshold is met
/// the next block stays at 128 KiB rather than being pre-split.
fn optimal_block_size(src_size: usize, block_size_max: usize, savings: isize) -> usize {
    if src_size < MAX_FULL_BLOCK || block_size_max < MAX_FULL_BLOCK {
        return src_size.min(block_size_max);
    }
    if savings < MIN_SAVINGS_FOR_SPLIT {
        return MAX_FULL_BLOCK;
    }
    MAX_FULL_BLOCK
}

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
    encode_frame_with_window(data, with_checksum, level, 0)
}

/// Encodes `data` as a zstd frame with an explicit window-log override
/// (as set via `ZSTD_c_windowLog` in the C reference; 0 = C default).
pub(crate) fn encode_frame_with_window(
    data: &[u8],
    with_checksum: bool,
    level: i32,
    window_log: u32,
) -> Result<Vec<u8>, Error> {
    let params = params_for_level_with_window(level, data.len(), window_log)?;
    let total = data.len();
    let block_size_max = max_block_size(&params);
    let window_size = 1u64 << params.window_log;

    // Frame loop (C reference: ZSTD_compress_frameChunk): serial blocks of
    // at most `optimal_block_size`, accumulating savings to gate pre-splitting.
    let mut blocks = Vec::new();
    let mut rest = data;
    let mut first_block = true;
    let mut savings = 0isize;
    while !rest.is_empty() {
        let block_size = optimal_block_size(rest.len(), block_size_max, savings);
        let last_block = rest.len() == block_size;
        let block = encode_block(&rest[..block_size], last_block, first_block, params)?;
        savings += block_size.cast_signed() - block.len().cast_signed();
        first_block = false;
        blocks.push(block);
        rest = &rest[block_size..];
    }
    // C reference: an empty frame emits a single last empty raw block
    // (ZSTD_writeEpilogue).
    if blocks.is_empty() {
        blocks.push(encode_raw_block(&[], true));
    }

    let single_segment = window_size >= total as u64;
    let header = FrameHeader {
        window_size: if single_segment {
            total as u64
        } else {
            window_size
        },
        single_segment,
        checksum: with_checksum,
        content_size: Some(total as u64),
        dict_id: None,
    };

    let mut out = Vec::new();
    write_magic(&mut out);
    write_header(&header, &mut out)?;
    for block in &blocks {
        out.extend_from_slice(block);
    }
    if header.checksum {
        write_checksum(checksum(data), &mut out);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decompress::frame::decompress_frame;

    #[test]
    fn single_segment_empty_frame_roundtrip() {
        let frame = encode_frame(&[], false, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame(&frame, &mut out).unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn single_segment_small_frame_roundtrips_and_is_checksummed() {
        let data = b"hello world";
        let frame = encode_frame(data, true, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame(&frame, &mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn single_segment_empty_frame_with_checksum() {
        let frame = encode_frame(&[], true, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame(&frame, &mut out).unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn rle_only_frame_roundtrip() {
        let data = vec![0xAA; 300];
        let frame = encode_frame(&data, false, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame(&frame, &mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn compressed_data_roundtrip() {
        let mut data = Vec::new();
        for i in 0..100u32 {
            data.push(b'a' + (i % 4) as u8);
        }
        let data = data.repeat(10);
        let frame = encode_frame(&data, false, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame(&frame, &mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn multi_block_frame_roundtrip() {
        let mut data = Vec::new();
        for i in 0..200_000u32 {
            data.push(b'a' + (i % 4) as u8);
        }
        let frame = encode_frame(&data, false, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame(&frame, &mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn last_block_flag_set_on_final_block() {
        let data = vec![0xAA; 100];
        let frame = encode_frame(&data, false, 3).unwrap();
        let r = &frame[4..];
        let (header, rest) = crate::format::header::parse::parse_header(r).unwrap();
        assert!(header.single_segment);
        let (block, _) =
            crate::decompress::block::parse_block_header(rest, header.window_size).unwrap();
        assert!(block.last_block);
    }

    #[test]
    fn optimal_block_size_min_when_small() {
        assert_eq!(optimal_block_size(5_000, 131_072, 0), 5_000);
        assert_eq!(optimal_block_size(5_000, 4_096, 0), 4_096);
    }

    #[test]
    fn optimal_block_size_full_when_savings_low() {
        assert_eq!(optimal_block_size(300_000, 131_072, 0), 131_072);
        assert_eq!(optimal_block_size(300_000, 131_072, 2), 131_072);
    }

    #[test]
    fn optimal_block_size_full_when_savings_high_without_pre_split() {
        // No preSplit module: savings >= 3 still yields a full 128 KiB block.
        assert_eq!(optimal_block_size(300_000, 131_072, 100), 131_072);
    }
}
