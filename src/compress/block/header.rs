//! Block header helpers: block/frame header bytes, raw/RLE emission, size caps.

use crate::compress::params::CParams;
use crate::parameters::Strategy;

/// Default `maxBlockSize` (C reference: `ZSTD_BLOCKSIZE_MAX`) — used when the
/// caller does not provide a `maxBlockSize` config value.
pub(crate) const DEFAULT_MAX_BLOCK_SIZE: usize = crate::compress::consts::BLOCKSIZE_MAX as usize;

pub(crate) const fn max_block_size(params: &CParams, config_max: usize) -> usize {
    let mut cap = config_max;
    let window_cap = 1usize << params.window_log.get();
    if window_cap < cap {
        cap = window_cap;
    }
    cap
}

pub(crate) fn block_header_bytes(last: bool, kind: u8, size: u32) -> Vec<u8> {
    let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
    v.to_le_bytes()[..3].to_vec()
}

/// Encodes a raw block (3-byte header + raw bytes).
pub(crate) fn encode_raw_block(data: &[u8], last_block: bool) -> Vec<u8> {
    let size = u32::try_from(data.len()).unwrap_or(0);
    let mut out = block_header_bytes(last_block, 0, size);
    out.extend_from_slice(data);
    out
}

/// Encodes an RLE block (3-byte header + 1 body byte).
pub(crate) fn encode_rle_block(byte: u8, count: u32, last_block: bool) -> Vec<u8> {
    let mut out = block_header_bytes(last_block, 1, count);
    out.push(byte);
    out
}

/// Minimum source size above which even the default compression attempt runs
/// (mirrors C `MIN_CBLOCK_SIZE + ZSTD_blockHeaderSize + 2` with `MIN_CBLOCK_SIZE=2`).
pub(crate) const MIN_PRESKIP_SIZE: usize = 2 + 3 + 1 + 1;

/// Maximum compressed body size below which an RLE block is preferred
/// (C reference: `rleMaxLength`).
pub(crate) const RLE_MAX_LENGTH: usize = 25;

/// Minimum compression required to emit a compressed block (C reference:
/// `ZSTD_minGain`, non-btultra: `srcSize >> 6 + 2`; BtUltra/BtUltra2: `srcSize >> (strat-1) + 2`).
pub(crate) const fn min_gain(src_size: usize, strategy: Strategy) -> usize {
    let minlog = match strategy {
        Strategy::BtUltra => 7,
        Strategy::BtUltra2 => 8,
        _ => 6,
    };
    (src_size >> minlog) + 2
}
