//! Block building: raw/RLE/compressed selection (Phase 3, subtask 3.1.4).
//!
//! A single block caps at 128 KiB regenerated size. Selection rule: RLE
//! (all bytes identical), raw (fallback), or compressed (when it beats the
//! raw encoding). Compressed blocks delegate literals encoding and sequences
//! encoding to `huffman.rs` and `sequences.rs`.

use super::btlazy2::btlazy2_sequences;
use super::btopt_sequences::{btopt_sequences, btultra2_sequences};
use super::double_fast::double_fast_sequences;
use super::fast::fast_sequences;
use super::greedy::greedy_sequences;
use super::hash_table::{HashTable, hash_ptr};
use super::huffman::{HuffmanTable, build_table, encode_stream, encode_stream_4, write_header};
use super::lazy::lazy_sequences;
use super::lazy2::lazy2_sequences;
use super::match_finding::longest_match;
use super::params::{CParams, Strategy};
use super::sequences::{
    CompressSeq, FseEntropy, LongLengthType, SeqStore, encode_sequences_section,
};
use crate::error::Error;

/// Maximum regenerated size of a single block (C reference: `ZSTD_MAX_BLOCK_SIZE`):
/// `MIN(maxBlockSize, 1 << windowLog)` where the default cap is 128 KiB.
const fn max_block_size(params: &CParams) -> usize {
    let mut cap = 131_072usize;
    let window_cap = 1usize << params.window_log;
    if window_cap < cap {
        cap = window_cap;
    }
    cap
}

fn block_header_bytes(last: bool, kind: u8, size: u32) -> Vec<u8> {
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
const MIN_PRESKIP_SIZE: usize = 2 + 3 + 1 + 1;

/// Maximum compressed body size below which an RLE block is preferred
/// (C reference: `rleMaxLength`).
const RLE_MAX_LENGTH: usize = 25;

/// Sort key mirroring the C reference `ZSTD_strategy` order (Fast=1 .. BtUltra2=9).
const fn strategy_order(strategy: Strategy) -> u8 {
    match strategy {
        Strategy::Fast => 1,
        Strategy::DFast => 2,
        Strategy::Greedy => 3,
        Strategy::Lazy => 4,
        Strategy::Lazy2 => 5,
        Strategy::BtLazy2 => 6,
        Strategy::BtOpt => 7,
        Strategy::BtUltra => 8,
        Strategy::BtUltra2 => 9,
    }
}

/// Minimum compression required to emit a compressed block (C reference:
/// `ZSTD_minGain`, non-btultra: `srcSize >> 6 + 2`; BtUltra/BtUltra2: `srcSize >> (strat-1) + 2`).
const fn min_gain(src_size: usize, strategy: Strategy) -> usize {
    let order = strategy_order(strategy);
    let minlog = if order >= 8 { order - 1 } else { 6 };
    (src_size >> minlog) + 2
}

/// Literal section header: 2 bits kind (2 = compressed), 2 bits `size_format`
/// (0 = 1-stream, 1 = 4-stream, 2 = 14-bit, 3 = 18-bit), then regenerated and
/// compressed sizes in LSB-first order (matching the parser).
fn literals_header_bytes(
    regenerated: u32,
    compressed: u32,
    single_stream: bool,
) -> Result<Vec<u8>, Error> {
    let (size_format, r_bits, c_bits) = if regenerated < 1024 && compressed < 1024 {
        (u32::from(!single_stream), 10u32, 10u32)
    } else if regenerated < 16_384 && compressed < 16_384 {
        (2, 14, 14)
    } else if regenerated < 262_144 && compressed < 262_144 {
        (3, 18, 18)
    } else {
        return Err(Error::InvalidBlock);
    };
    let total_bits = 4 + r_bits + c_bits;
    let n_bytes = (total_bits as usize).div_ceil(8);
    let wide = 2u64
        | (u64::from(size_format) << 2)
        | (u64::from(regenerated) << 4)
        | (u64::from(compressed) << (4 + r_bits));
    let bytes = wide.to_le_bytes();
    Ok(bytes[..n_bytes].to_vec())
}

/// Encodes the Huffman `CTable` header (weights) per C `HUF_writeCTable_wksp`.
fn encode_huffman_tree_header(table: &HuffmanTable) -> Result<Vec<u8>, Error> {
    write_header(table, 131_072)
}

/// Builds the matching-finding sequences and literals for `data`.
fn build_sequences(data: &[u8], params: CParams) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    if params.strategy == Strategy::Fast {
        return fast_sequences(data, &params);
    }
    if params.strategy == Strategy::DFast {
        return double_fast_sequences(data, &params);
    }
    if params.strategy == Strategy::Greedy {
        return greedy_sequences(data, &params);
    }
    if params.strategy == Strategy::Lazy {
        return lazy_sequences(data, &params);
    }
    if params.strategy == Strategy::Lazy2 {
        return lazy2_sequences(data, &params);
    }
    if params.strategy == Strategy::BtLazy2 {
        return btlazy2_sequences(data, &params);
    }
    if params.strategy == Strategy::BtOpt {
        return btopt_sequences(data, &params, 0);
    }
    if params.strategy == Strategy::BtUltra {
        return btopt_sequences(data, &params, 2);
    }
    if params.strategy == Strategy::BtUltra2 {
        return btultra2_sequences(data, &params);
    }
    let window_size = 1usize << params.window_log;
    let mut table = HashTable::new(params.hash_log);
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    let mut pending_start = 0usize;
    let mut pos = 0usize;
    while pos < data.len() {
        let hash = hash_ptr(&data[pos..], params.hash_log, params.min_match);
        let min_match = usize::try_from(params.min_match).map_err(|_| Error::InvalidBlock)?;
        let match_found = longest_match(
            data,
            &table,
            pos,
            window_size,
            min_match,
            params.hash_log,
            params.min_match,
        );
        table.insert(hash, u32::try_from(pos).map_err(|_| Error::InvalidBlock)?);
        if let Some(m) = match_found {
            literals.extend_from_slice(&data[pending_start..pos]);
            sequences.push(CompressSeq::plain(
                u32::try_from(pos - pending_start).map_err(|_| Error::InvalidBlock)?,
                m.offset,
                m.length,
            )?);
            pos += m.length as usize;
            pending_start = pos;
        } else {
            pos += 1;
        }
    }
    if pending_start < data.len() {
        literals.extend_from_slice(&data[pending_start..]);
    }
    Ok((literals, sequences))
}

fn histogram(symbols: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    for &s in symbols {
        counts[usize::from(s)] += 1;
    }
    counts
}

/// Encodes a compressed block body: literals section (tree header + stream) +
/// sequences section (nbSeq header + seqHead + per-type table bodies + bitstream).
///
/// Errors when the literals histogram cannot be tabled (e.g. a single symbol),
/// which the caller falls back to raw.
fn encode_compressed_body(
    data: &[u8],
    literals: &[u8],
    sequences: Vec<CompressSeq>,
    params: CParams,
    out: &mut Vec<u8>,
) -> Result<usize, Error> {
    if data.is_empty() {
        return Err(Error::InvalidBlock);
    }
    let counts = histogram(literals);
    let table = build_table(&counts, 11)?;
    let tree_header = encode_huffman_tree_header(&table)?;
    let single_stream = literals.len() <= 128;
    let stream = if single_stream {
        encode_stream(&table, literals)?
    } else {
        encode_stream_4(&table, literals)?
    };
    let compressed_len = tree_header.len() + stream.len();
    let lit_header = literals_header_bytes(
        u32::try_from(literals.len()).map_err(|_| Error::InvalidBlock)?,
        u32::try_from(compressed_len).map_err(|_| Error::InvalidBlock)?,
        single_stream,
    )?;

    let mut store = SeqStore {
        sequences,
        ll_code: Vec::new(),
        of_code: Vec::new(),
        ml_code: Vec::new(),
        long_length_type: LongLengthType::None,
        long_length_pos: 0,
    };
    let prev = FseEntropy::default();
    let mut next = FseEntropy::default();
    let seq_section_start = out.len();
    out.extend_from_slice(&lit_header);
    out.extend_from_slice(&tree_header);
    out.extend_from_slice(&stream);
    let _seq_section_len = encode_sequences_section(
        &mut store,
        &prev,
        &mut next,
        u32::from(strategy_order(params.strategy)),
        out,
    )?;
    let size = out.len() - seq_section_start;
    if size > max_block_size(&params) {
        return Err(Error::InvalidBlock);
    }
    Ok(size)
}

/// Encodes one block: raw/RLE/compressed selection. `first_block` mirrors the
/// C reference, which suppresses RLE emission for the first frame block.
fn encode_block(
    data: &[u8],
    last_block: bool,
    first_block: bool,
    params: CParams,
) -> Result<Vec<u8>, Error> {
    if data.is_empty() {
        return Ok(encode_raw_block(data, last_block));
    }
    // C-faithful pre-skip: below the minimum block size, never attempt compression.
    if data.len() < MIN_PRESKIP_SIZE {
        return Ok(encode_raw_block(data, last_block));
    }
    let (literals, sequences) = build_sequences(data, params)?;
    let mut body = Vec::new();
    let compressed = encode_compressed_body(data, &literals, sequences, params, &mut body);
    match compressed {
        Ok(c_size) => {
            let all_identical = data.iter().all(|&b| b == data[0]);
            // RLE suppression (C reference: `cSize < rleMaxLength && ZSTD_isRLE(ip, srcSize)`
            // and not the first block).
            if !first_block && c_size < RLE_MAX_LENGTH && all_identical {
                return Ok(encode_rle_block(
                    data[0],
                    u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?,
                    last_block,
                ));
            }
            // Savings accounting (C reference: `ZSTD_minGain`).
            let max_c_size = data.len() - min_gain(data.len(), params.strategy);
            if c_size >= max_c_size {
                return Ok(encode_raw_block(data, last_block));
            }
            let raw_len = data.len() + 3;
            let compressed_len = body.len() + 3;
            if compressed_len < raw_len {
                // C reference: the compressed block header stores the compressed
                // body size, not the regenerated size.
                let mut out = block_header_bytes(last_block, 2, u32::try_from(c_size).unwrap_or(0));
                out.extend_from_slice(&body);
                Ok(out)
            } else {
                Ok(encode_raw_block(data, last_block))
            }
        }
        Err(_) => Ok(encode_raw_block(data, last_block)),
    }
}

/// Splits `data` into <= `max_block_size` blocks and encodes each one. The last
/// block is marked. Returns the blocks in order.
pub(crate) fn build_blocks(data: &[u8], params: CParams) -> Result<Vec<Vec<u8>>, Error> {
    let mut blocks = Vec::new();
    let mut rest = data;
    let max_block = max_block_size(&params);
    let mut first_block = true;
    while rest.len() > max_block {
        blocks.push(encode_block(
            &rest[..max_block],
            false,
            first_block,
            params,
        )?);
        first_block = false;
        rest = &rest[max_block..];
    }
    blocks.push(encode_block(rest, true, first_block, params)?);
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_block_roundtrip() {
        let data = b"abcdef";
        let block = encode_raw_block(data, true);
        assert_eq!(block.len(), 3 + 6);
        assert_eq!(block[3], b'a');
    }

    #[test]
    fn rle_block_roundtrip() {
        let block = encode_rle_block(0xAA, 5, true);
        assert_eq!(block.len(), 4);
        assert_eq!(block[3], 0xAA);
    }

    #[test]
    fn build_sequences_finds_known_match() {
        let data = b"ABCDEFGHABCDEFGHABCDEFGH";
        let (literals, seq) = build_sequences(
            data,
            CParams {
                window_log: 20,
                chain_log: 16,
                hash_log: 8,
                search_log: 2,
                min_match: 3,
                target_length: 0,
                strategy: Strategy::BtUltra2,
            },
        )
        .unwrap();
        assert_eq!(literals, b"ABCDEFGH");
        assert_eq!(seq.len(), 1);
        assert_eq!(seq[0].literals_length, 8);
        assert_eq!(seq[0].match_length, 16);
    }
}
