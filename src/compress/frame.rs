//! Frame assembly: header, content size, checksum, last-block flag (Phase 3, subtask 3.1.4).
//!
//! Builds a single-segment frame for data that fits one block, otherwise a
//! multi-segment frame with 128 KiB blocks. Checksum is only written when the
//! content is non-empty (matching the C reference).

use crate::error::Error;
use crate::format::checksum::{checksum, write_checksum};
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::write_magic;

use super::block::build_blocks;
use super::params::params_for_level_with_window;

/// Maximum regenerated size of a single block (C reference: 128 KiB).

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
    let blocks = build_blocks(data, params)?;
    let total = data.len() as u64;
    // C reference: singleSegment = contentSizeFlag && (windowSize >= pledgedSrcSize)
    let window_size = 1u64 << params.window_log;
    let single_segment = window_size >= total;
    let checksum_flag = with_checksum && !data.is_empty();
    let header = FrameHeader {
        window_size: if single_segment {
            total
        } else {
            window_size
        },
        single_segment,
        checksum: checksum_flag,
        content_size: Some(total),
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
}
