//! Block building: raw/RLE/compressed selection (Phase 3, subtask 3.1.4).
//!
//! A single block caps at 128 KiB regenerated size. Selection rule: RLE
//! (all bytes identical), raw (fallback), or compressed (when it beats the
//! raw encoding). Compressed blocks delegate literals encoding and sequences
//! encoding to `huffman.rs` and `sequences.rs`.

use super::btlazy2::btlazy2_sequences;
use super::btopt_sequences::{btopt_sequences, btultra2_sequences};
use super::double_fast::{DoubleFastShared, double_fast_sequences};
use super::fast::fast_sequences;
use super::greedy::greedy_sequences;
use super::hash_table::{HashTable, hash_ptr};
use super::huffman::{
    HuffmanTable, build_table, encode_stream, encode_stream_4, estimate_compressed_size,
    optimal_huff_log, validate_c_table, write_header,
};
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
pub(crate) const fn max_block_size(params: &CParams) -> usize {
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
///
/// Raw literals section (C `ZSTD_noCompressLiterals`): kind=0, `size_format`
/// encodes the field width (1 byte: kind 2 bits + size 5 bits; 2 bytes: 12-bit;
/// 4 bytes: 20-bit), then the literals are stored verbatim.
fn raw_literals_bytes(literals: &[u8]) -> Result<Vec<u8>, Error> {
    let src = literals.len();
    let fl_size = 1 + u8::from(src > 31) + u8::from(src > 4095);
    let mut out = Vec::new();
    match fl_size {
        1 => out.push(u8::try_from(src << 3).map_err(|_| Error::InvalidBlock)?),
        2 => {
            let v = (1u32 << 2) | (u32::try_from(src).map_err(|_| Error::InvalidBlock)? << 4);
            out.extend_from_slice(&v.to_le_bytes()[..2]);
        }
        _ => {
            // The C reference writes a full LE32 (4 bytes) but then overwrites
            // the padding byte with the first literal, so effectively the
            // header is 3 bytes (2-2-20 bits).
            let v = (3u32 << 2) | (u32::try_from(src).map_err(|_| Error::InvalidBlock)? << 4);
            out.extend_from_slice(&v.to_le_bytes()[..3]);
        }
    }
    out.extend_from_slice(literals);
    Ok(out)
}
fn literals_header_bytes(
    regenerated: u32,
    compressed: u32,
    single_stream: bool,
    h_type: u8,
) -> Result<Vec<u8>, Error> {
    // lhSize follows the C reference (ZSTD_compressLiterals): size_format is
    // derived from regenerated size only; the stream flag (bit 2) encodes the
    // 4-stream count for 10-bit headers. Bits 0-1 carry hType (2 = fresh, 3 = repeat).
    let (size_format, r_bits, c_bits) = if regenerated < 1024 {
        (u32::from(!single_stream), 10u32, 10u32)
    } else if regenerated < 16_384 {
        (2, 14, 14)
    } else if regenerated < 262_144 {
        (3, 18, 18)
    } else {
        return Err(Error::InvalidBlock);
    };
    let total_bits = 4 + r_bits + c_bits;
    let n_bytes = (total_bits as usize).div_ceil(8);
    let wide = u64::from(h_type)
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

/// Repeat mode of a stored Huffman table (C `HUF_repeat`): none / check / valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepeatMode {
    None,
    Check,
    Valid,
}

/// Previous-block Huffman table retained across blocks of a frame. Mirrors the
/// C reference's `nextHuf`/`prevHuf` pair: checked tables (fresh table built in
/// an earlier block) are re-validated against the current histogram before reuse
/// (`Check`), and tables known-valid are reused directly (`Valid`).
#[derive(Debug, Clone)]
pub(crate) struct PrevHufTable {
    table: HuffmanTable,
    repeat_mode: RepeatMode,
}

/// Outcome of a literals-only section encoding: the section header is appended
/// to `out` together with the content (tree header + stream, raw bytes, or an
/// RLE marker) and the sequences section.
#[derive(Debug)]
pub(crate) struct EncodedLiteralSection {
    /// Bytes appended to `out` (header + content + sequences).
    pub(crate) size: usize,
    /// Fresh Huffman table to retain for the next block (`Check` mode), if one
    /// was built. Reused tables (`hType=3`) and RLE/raw sections carry none.
    pub(crate) fresh_table: Option<HuffmanTable>,
}

/// Frame-level match-finding state. Mirrors the C reference's `matchState`,
/// which persists across blocks of a frame so matches may point back into a
/// previous block within the window.
pub(crate) struct FrameShared {
    dfast: Option<DoubleFastShared>,
    fallback_table: Option<HashTable>,
    prev_huf: Option<PrevHufTable>,
    pub(crate) prefix_len: usize,
}

impl FrameShared {
    pub(crate) const fn new() -> Self {
        Self {
            dfast: None,
            fallback_table: None,
            prev_huf: None,
            prefix_len: 0,
        }
    }
}

/// Window-aware scaffold match-finder used when a dictionary prefix is present
/// (`shared.prefix_len > 0`). Prefix positions are seeded into the shared table once, so
/// matches can point into the dictionary content.
fn dict_window_sequences(
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    params: CParams,
    shared: &mut FrameShared,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let window_size = 1usize << params.window_log;
    let table = shared.fallback_table.get_or_insert_with(|| {
        let mut t = HashTable::new(params.hash_log);
        let begin = block_start.saturating_sub(window_size);
        let min_match = usize::try_from(params.min_match).unwrap_or(4);
        for pos in begin..block_start {
            if pos + min_match > frame.len() {
                break;
            }
            let h = hash_ptr(&frame[pos..], params.hash_log, params.min_match);
            t.insert(h, u32::try_from(pos).unwrap_or(u32::MAX));
        }
        t
    });
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    let mut pending_start = block_start;
    let mut pos = block_start;
    while pos < block_end {
        let hash = hash_ptr(&frame[pos..], params.hash_log, params.min_match);
        let min_match = usize::try_from(params.min_match).map_err(|_| Error::InvalidBlock)?;
        let match_found = longest_match(
            frame,
            table,
            pos,
            window_size,
            min_match,
            params.hash_log,
            params.min_match,
        );
        table.insert(hash, u32::try_from(pos).map_err(|_| Error::InvalidBlock)?);
        if let Some(m) = match_found {
            let length = (m.length as usize).min(block_end - pos);
            literals.extend_from_slice(&frame[pending_start..pos]);
            sequences.push(CompressSeq::plain(
                u32::try_from(pos - pending_start).map_err(|_| Error::InvalidBlock)?,
                m.offset,
                u32::try_from(length).map_err(|_| Error::InvalidBlock)?,
            )?);
            pos += length;
            pending_start = pos;
        } else {
            pos += 1;
        }
    }
    if pending_start < block_end {
        literals.extend_from_slice(&frame[pending_start..block_end]);
    }
    Ok((literals, sequences))
}

/// Builds the matching-finding sequences and literals for the block
/// `frame[block_start..block_end]`. Matches may point back into earlier blocks
/// of the same frame (absolute positions).
pub(crate) fn build_sequences(
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    params: CParams,
    shared: &mut FrameShared,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let block = &frame[block_start..block_end];
    // With a dictionary prefix, the strategy matchers in this core have no
    // dict-window support, so use the window-aware scaffold matcher with prefix
    // positions seeded into the table.
    if shared.prefix_len > 0 {
        return dict_window_sequences(frame, block_start, block_end, params, shared);
    }
    if params.strategy == Strategy::Fast {
        return fast_sequences(block, &params);
    }
    if params.strategy == Strategy::DFast {
        let shared_dfast = shared
            .dfast
            .get_or_insert_with(|| DoubleFastShared::new(params.hash_log, params.chain_log));
        return double_fast_sequences(frame, block_start, block_end, &params, shared_dfast);
    }
    if params.strategy == Strategy::Greedy {
        return greedy_sequences(block, &params);
    }
    if params.strategy == Strategy::Lazy {
        return lazy_sequences(block, &params);
    }
    if params.strategy == Strategy::Lazy2 {
        return lazy2_sequences(block, &params);
    }
    if params.strategy == Strategy::BtLazy2 {
        return btlazy2_sequences(block, &params);
    }
    if params.strategy == Strategy::BtOpt {
        return btopt_sequences(block, &params, 0);
    }
    if params.strategy == Strategy::BtUltra {
        return btopt_sequences(block, &params, 2);
    }
    if params.strategy == Strategy::BtUltra2 {
        return btultra2_sequences(block, &params);
    }
    let window_size = 1usize << params.window_log;
    let table = shared
        .fallback_table
        .get_or_insert_with(|| HashTable::new(params.hash_log));
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    let mut pending_start = block_start;
    let mut pos = block_start;
    while pos < block_end {
        let hash = hash_ptr(&frame[pos..], params.hash_log, params.min_match);
        let min_match = usize::try_from(params.min_match).map_err(|_| Error::InvalidBlock)?;
        let match_found = longest_match(
            frame,
            table,
            pos,
            window_size,
            min_match,
            params.hash_log,
            params.min_match,
        );
        table.insert(hash, u32::try_from(pos).map_err(|_| Error::InvalidBlock)?);
        if let Some(m) = match_found {
            // Cap the match at the block end (the block boundary ends the sequence).
            let length = (m.length as usize).min(block_end - pos);
            literals.extend_from_slice(&frame[pending_start..pos]);
            sequences.push(CompressSeq::plain(
                u32::try_from(pos - pending_start).map_err(|_| Error::InvalidBlock)?,
                m.offset,
                u32::try_from(length).map_err(|_| Error::InvalidBlock)?,
            )?);
            pos += length;
            pending_start = pos;
        } else {
            pos += 1;
        }
    }
    if pending_start < block_end {
        literals.extend_from_slice(&frame[pending_start..block_end]);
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
/// C reference: single-symbol literals emit the `set_rle` literals section
/// (`ZSTD_compressRleLiteralsBlock`) instead of a Huffman table.
fn encode_sequences_tail(
    sequences: Vec<CompressSeq>,
    params: CParams,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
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
    encode_sequences_section(
        &mut store,
        &prev,
        &mut next,
        u32::from(strategy_order(params.strategy)),
        out,
    )?;
    Ok(())
}

fn raw_literals_section(
    literals: &[u8],
    sequences: Vec<CompressSeq>,
    params: CParams,
    out: &mut Vec<u8>,
) -> Result<EncodedLiteralSection, Error> {
    let start = out.len();
    out.extend_from_slice(&raw_literals_bytes(literals)?);
    encode_sequences_tail(sequences, params, out)?;
    Ok(EncodedLiteralSection {
        size: out.len() - start,
        fresh_table: None,
    })
}

fn encode_rle_literals_section(
    out: &mut Vec<u8>,
    literals: &[u8],
    sequences: Vec<CompressSeq>,
    params: CParams,
    src_size_u32: u32,
) -> Result<EncodedLiteralSection, Error> {
    let fl_size = 1 + u8::from(src_size_u32 > 31) + u8::from(src_size_u32 > 4095);
    let mut lit_header = Vec::new();
    match fl_size {
        1 => {
            lit_header
                .push(1u8 + (u8::try_from(src_size_u32).map_err(|_| Error::InvalidBlock)? << 3));
        }
        2 => {
            let v = 1u32 + (1u32 << 2) + (src_size_u32 << 4);
            lit_header.extend_from_slice(&v.to_le_bytes()[..2]);
        }
        _ => {
            let v = 1u32 + (3u32 << 2) + (src_size_u32 << 4);
            lit_header.extend_from_slice(&v.to_le_bytes()[..3]);
        }
    }
    lit_header.push(literals[0]);
    let start = out.len();
    out.extend_from_slice(&lit_header);
    encode_sequences_tail(sequences, params, out)?;
    Ok(EncodedLiteralSection {
        size: out.len() - start,
        fresh_table: None,
    })
}

fn encode_stream_with(
    single_stream: bool,
    table: &HuffmanTable,
    symbols: &[u8],
) -> Result<Vec<u8>, Error> {
    if single_stream {
        encode_stream(table, symbols)
    } else {
        encode_stream_4(table, symbols)
    }
}

/// Heuristic outcome of the literals compression pass (mirrors
/// `HUF_compress_internal`): stream bytes for the compressed/repeat path, or
/// a raw/RLE decision.
enum HufOutcome {
    /// Raw literals section (no stream).
    Raw,
    /// Single-symbol literals: RLE section.
    Rle,
    /// Reused previous table (hType=3); `stream` = content bytes.
    Repeat {
        stream: Vec<u8>,
        single_stream: bool,
    },
    /// Fresh table (hType=2); `stream` = content bytes, `table` retained for next block.
    Fresh {
        stream: Vec<u8>,
        table: Box<HuffmanTable>,
        tree_header: Vec<u8>,
        single_stream: bool,
    },
}

fn huf_compress(
    literals: &[u8],
    sequences: &[CompressSeq],
    params: CParams,
    prev_huf: Option<&PrevHufTable>,
) -> Result<HufOutcome, Error> {
    let src_size = literals.len();
    let src_size_u32 = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
    let order = usize::from(strategy_order(params.strategy));
    let lh_size = 3 + usize::from(src_size >= 1024) + usize::from(src_size >= 16_384);

    let mut repeat = prev_huf.map_or(RepeatMode::None, |p| p.repeat_mode);
    let prev_table = prev_huf.map(|p| &p.table);

    let prefer_repeat = order < 4 && src_size <= 1024;
    let optimal_depth = order >= 8;
    let suspect_uncompressible = sequences.is_empty() || src_size / sequences.len() >= 20;
    let num_sym = |count: &[u32; 256]| count.iter().copied().max().unwrap_or(0);

    let single_stream = if repeat == RepeatMode::Valid && lh_size == 3 {
        true
    } else {
        src_size < 256
    };

    // PreferRepeat && repeat == valid: early return reusing the table.
    if prefer_repeat && repeat == RepeatMode::Valid {
        let table = prev_table.ok_or(Error::InvalidBlock)?;
        let stream = encode_stream_with(single_stream, table, literals)?;
        return Ok(HufOutcome::Repeat {
            stream,
            single_stream,
        });
    }

    // suspectUncompressible: sample first/last 4096 bytes; if likely
    // incompressible, bail out raw (C `HUF_compress_internal`).
    if suspect_uncompressible && src_size >= 40960 {
        let mut first = [0u32; 256];
        let mut last = [0u32; 256];
        for &b in &literals[..4096] {
            first[usize::from(b)] += 1;
        }
        for &b in &literals[src_size - 4096..] {
            last[usize::from(b)] += 1;
        }
        let largest_begin = num_sym(&first);
        let largest_end = num_sym(&last);
        if largest_begin + largest_end <= ((2 * 4096) >> 7) + 4 {
            return Ok(HufOutcome::Raw);
        }
    }

    // Histogram.
    let counts = histogram(literals);
    let max_symbol_value = counts
        .iter()
        .rposition(|&c| c > 0)
        .ok_or(Error::InvalidBlock)?;
    let largest = num_sym(&counts);

    if largest == src_size_u32 {
        // Only one literal symbol: RLE section.
        return Ok(HufOutcome::Rle);
    }
    if largest <= u32::try_from(src_size >> 7).map_err(|_| Error::InvalidBlock)? + 4 {
        // Likely not compressible enough.
        return Ok(HufOutcome::Raw);
    }

    // Validate the previous table.
    if repeat == RepeatMode::Check {
        let ok = prev_table.is_some_and(|t| validate_c_table(t, &counts, max_symbol_value));
        if !ok {
            repeat = RepeatMode::None;
        }
    }

    // PreferRepeat && repeat != none: reuse the table.
    if prefer_repeat && repeat != RepeatMode::None {
        let table = prev_table.ok_or(Error::InvalidBlock)?;
        let stream = encode_stream_with(single_stream, table, literals)?;
        return Ok(HufOutcome::Repeat {
            stream,
            single_stream,
        });
    }

    // Build the fresh table.
    let huff_log = optimal_huff_log(&counts, max_symbol_value, src_size, 11, optimal_depth);
    let table = build_table(&counts, huff_log)?;
    let tree_header = encode_huffman_tree_header(&table)?;
    let h_size = tree_header.len();
    let new_size = estimate_compressed_size(&table, &counts, max_symbol_value);

    if repeat != RepeatMode::None {
        let old_size = prev_table.map_or(usize::MAX, |t| {
            estimate_compressed_size(t, &counts, max_symbol_value)
        });
        if old_size <= h_size + new_size || h_size + 12 >= src_size {
            let table = prev_table.ok_or(Error::InvalidBlock)?;
            let stream = encode_stream_with(single_stream, table, literals)?;
            return Ok(HufOutcome::Repeat {
                stream,
                single_stream,
            });
        }
    }

    // Fresh table: write header into the stream buffer, then encode.
    if h_size + 12 >= src_size {
        return Ok(HufOutcome::Raw);
    }
    let stream = encode_stream_with(single_stream, &table, literals)?;
    Ok(HufOutcome::Fresh {
        stream,
        table: Box::new(table),
        tree_header,
        single_stream,
    })
}

pub(crate) fn encode_compressed_body(
    data: &[u8],
    literals: &[u8],
    sequences: Vec<CompressSeq>,
    params: CParams,
    out: &mut Vec<u8>,
    prev_huf: Option<&PrevHufTable>,
) -> Result<EncodedLiteralSection, Error> {
    if data.is_empty() {
        return Err(Error::InvalidBlock);
    }
    let src_size = literals.len();
    let src_size_u32 = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
    let order = usize::from(strategy_order(params.strategy));

    // minLiteralsToCompress (C `ZSTD_minLiteralsToCompress`).
    let shift = 9usize.saturating_sub(order).min(3);
    let repeat = prev_huf.map_or(RepeatMode::None, |p| p.repeat_mode);
    let mintc = if repeat == RepeatMode::Valid {
        6
    } else {
        8usize << shift
    };
    if src_size < mintc {
        return raw_literals_section(literals, sequences, params, out);
    }

    let outcome = huf_compress(literals, &sequences, params, prev_huf)?;
    let c_lit_size: u32 = match &outcome {
        HufOutcome::Raw => 0,
        HufOutcome::Rle => 1,
        HufOutcome::Repeat { stream, .. } => {
            u32::try_from(stream.len()).map_err(|_| Error::InvalidBlock)?
        }
        HufOutcome::Fresh {
            stream,
            tree_header,
            ..
        } => u32::try_from(tree_header.len() + stream.len()).map_err(|_| Error::InvalidBlock)?,
    };

    // minGain check (C `ZSTD_compressLiterals`): emit raw when the section
    // does not beat the raw literals section.
    let min_gain_c = min_gain(src_size, params.strategy);
    if c_lit_size == 0 || c_lit_size as usize >= src_size.saturating_sub(min_gain_c) {
        return raw_literals_section(literals, sequences, params, out);
    }

    // Single-symbol literals: RLE section (C `ZSTD_compressRleLiteralsBlock`).
    if c_lit_size == 1 {
        let all_identical = literals.iter().all(|&b| b == literals[0]);
        if src_size >= 8 || all_identical {
            return encode_rle_literals_section(out, literals, sequences, params, src_size_u32);
        }
    }

    let start = out.len();
    let mut fresh_table = None;
    match outcome {
        HufOutcome::Raw => {
            unreachable!("minGain already rejects a raw literals section (cLitSize == 0)")
        }
        HufOutcome::Rle => unreachable!("single-symbol literals already emitted the RLE section"),
        HufOutcome::Repeat {
            stream,
            single_stream,
        } => {
            let lit_header = literals_header_bytes(
                src_size_u32,
                u32::try_from(stream.len()).map_err(|_| Error::InvalidBlock)?,
                single_stream,
                3,
            )?;
            out.extend_from_slice(&lit_header);
            out.extend_from_slice(&stream);
        }
        HufOutcome::Fresh {
            stream,
            table,
            tree_header,
            single_stream,
        } => {
            let lit_header = literals_header_bytes(
                src_size_u32,
                u32::try_from(tree_header.len() + stream.len()).map_err(|_| Error::InvalidBlock)?,
                single_stream,
                2,
            )?;
            out.extend_from_slice(&lit_header);
            out.extend_from_slice(&tree_header);
            out.extend_from_slice(&stream);
            fresh_table = Some(*table);
        }
    }
    encode_sequences_tail(sequences, params, out)?;
    let size = out.len() - start;
    if size > max_block_size(&params) {
        return Err(Error::InvalidBlock);
    }
    Ok(EncodedLiteralSection { size, fresh_table })
}

/// Encodes one block: raw/RLE/compressed selection. `first_block` mirrors the
/// C reference, which suppresses RLE emission for the first frame block.
pub(crate) fn encode_block(
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    last_block: bool,
    first_block: bool,
    params: CParams,
    shared: &mut FrameShared,
) -> Result<Vec<u8>, Error> {
    let data = &frame[block_start..block_end];
    if data.is_empty() {
        return Ok(encode_raw_block(data, last_block));
    }
    // C-faithful pre-skip: below the minimum block size, never attempt compression.
    if data.len() < MIN_PRESKIP_SIZE {
        return Ok(encode_raw_block(data, last_block));
    }
    let (literals, sequences) = build_sequences(frame, block_start, block_end, params, shared)?;
    let mut body = Vec::new();
    let compressed = encode_compressed_body(
        data,
        &literals,
        sequences,
        params,
        &mut body,
        shared.prev_huf.as_ref(),
    );
    match compressed {
        Ok(section) => {
            // Fresh table produced by this block is retained for the next block
            // (C `confirmRepcodesAndEntropyTables`), carried forward in Check mode.
            if let Some(table) = section.fresh_table {
                shared.prev_huf = Some(PrevHufTable {
                    table,
                    repeat_mode: RepeatMode::Check,
                });
            }
            let c_size = section.size;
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
    fn single_symbol_literals_emit_rle_section_not_raw_fallback() {
        // Regression: single-symbol literals used to fail `build_table`
        // (`InvalidHuffmanTable`) and fall back to a raw block, diverging byte-exactly
        // from the C reference (set_rle literals section).
        let data = vec![b'x'; 100];
        let literals = vec![b'x'; 100];
        let sequences = Vec::new();
        let params = CParams {
            window_log: 20,
            chain_log: 16,
            hash_log: 8,
            search_log: 2,
            min_match: 3,
            target_length: 0,
            strategy: Strategy::DFast,
        };
        let mut body = Vec::new();
        let section = encode_compressed_body(&data, &literals, sequences, params, &mut body, None)
            .expect("single-symbol literals must encode, not error");
        // flSize=2 for 32..4095 literals; header starts with set_rle (bits 0-1).
        assert!(section.size > 0);
        // First byte of the literals section is the set_rle marker (hType=1).
        assert_eq!(body[0] & 3, 1);
    }

    #[test]
    fn build_sequences_finds_known_match() {
        let data = b"ABCDEFGHABCDEFGHABCDEFGH";
        let (literals, seq) = build_sequences(
            data,
            0,
            data.len(),
            CParams {
                window_log: 20,
                chain_log: 16,
                hash_log: 8,
                search_log: 2,
                min_match: 3,
                target_length: 0,
                strategy: Strategy::BtUltra2,
            },
            &mut FrameShared::new(),
        )
        .unwrap();
        assert_eq!(literals, b"ABCDEFGH");
        assert_eq!(seq.len(), 1);
        assert_eq!(seq[0].literals_length, 8);
        assert_eq!(seq[0].match_length, 16);
    }

    fn text_data(n: usize) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut counter = 0usize;
        while buf.len() < n {
            buf.extend_from_slice(
                format!("line {counter:06}: the quick brown fox jumps over the lazy dog\n")
                    .as_bytes(),
            );
            counter += 1;
        }
        buf.truncate(n);
        buf
    }

    // Failing test reproducing the L3 divergence (docs/3.4.7.4-l3-huf-repeat.md):
    // block 1 must reuse block 0's Huffman table (set_repeat, hType=3), with
    // block 0 emitting a fresh table (hType=2). Before the fix, every block
    // emits hType=2, so block 1's literals header always carries hType=2.
    #[test]
    fn second_block_emits_set_repeat_with_valid_previous_table() {
        let data = text_data(2 * 5000);
        let params =
            crate::compress::params::params_for_level_with_window(3, data.len(), 13).unwrap();
        let mut shared = FrameShared::new();
        let block0 = encode_block(&data, 0, 5000, false, true, params, &mut shared).unwrap();
        let block1 =
            encode_block(&data, 5000, data.len(), false, false, params, &mut shared).unwrap();
        // Block header: 3 bytes; then literals header (2 bits hType + size bits).
        let h_type = |block: &[u8]| block[3] & 0x3;
        assert_eq!(
            h_type(&block0),
            2,
            "block 0 must emit a fresh table (hType=2)"
        );
        assert_eq!(
            h_type(&block1),
            3,
            "block 1 must reuse block 0's Huffman table (hType=3, set_repeat)"
        );
    }
}
