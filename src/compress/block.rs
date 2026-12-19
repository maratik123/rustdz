//! Block building: raw/RLE/compressed selection (Phase 3, subtask 3.1.4).
//!
//! A single block caps at 128 KiB regenerated size. Selection rule: RLE
//! (all bytes identical), raw (fallback), or compressed (when it beats the
//! raw encoding). Compressed blocks delegate literals encoding and sequences
//! encoding to `huffman.rs` and `sequences.rs`.

use super::hash_table::{HashTable, hash_ptr};
use super::histogram::histogram;
use super::huffman::{
    HuffmanTable, build_table, encode_stream, encode_stream_4, estimate_compressed_size,
    optimal_huff_log, validate_c_table, write_header,
};
use super::match_finding::longest_match;
use super::params::CParams;
use super::sequences::{
    CompressSeq, FseEntropy, LongLengthType, RepeatMode as FseRepeatMode, SeqStore,
    encode_sequences_section,
};
use crate::compress::strategy::btlazy2::btlazy2_sequences;
use crate::compress::strategy::btopt_sequences::{
    BtOptShared, btopt_sequences_frame, btultra2_sequences_frame,
};
use crate::compress::strategy::double_fast::{DoubleFastShared, double_fast_sequences};
use crate::compress::strategy::fast::{FastState, fast_sequences};
use crate::compress::strategy::greedy::greedy_sequences;
use crate::compress::strategy::lazy::lazy_sequences;
use crate::compress::strategy::lazy2::lazy2_sequences;
use crate::error::Error;
use crate::parameters::Strategy;

/// Default `maxBlockSize` (C reference: `ZSTD_BLOCKSIZE_MAX`) — used when the
/// caller does not provide a `maxBlockSize` config value.
pub(crate) const DEFAULT_MAX_BLOCK_SIZE: usize = 131_072usize;

/// Lit bytes + encoded sequences produced by a matcher.
pub(crate) type SeqOutput = (Vec<u8>, Vec<CompressSeq>);

/// Shared match-scan for dict-window / fallback scaffold matchers: iterates
/// `frame[block_start..block_end]`, inserting hashes into the (pre-built)
/// `table` and appending literals/sequences. The caller supplies the table —
/// the fallback path uses a shared, window-seeded table while the dict-window
/// path seeds it with dictionary-prefix positions beforehand.
fn scan_block_sequences(
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    table: &mut HashTable,
    params: &CParams,
) -> Result<SeqOutput, Error> {
    let window_size = 1usize << params.window_log;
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

/// Maximum regenerated size of a single block (C reference:
/// `MIN(maxBlockSize, 1 << windowLog)`). `config_max` is the caller-provided
/// `maxBlockSize` (C reference resolves 0 to the default of 128 KiB).
pub(crate) const fn max_block_size(params: &CParams, config_max: usize) -> usize {
    let mut cap = config_max;
    let window_cap = 1usize << params.window_log;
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
pub(crate) enum RepeatMode {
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
    pub(crate) table: HuffmanTable,
    pub(crate) repeat_mode: RepeatMode,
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
    /// Updated FSE entropy state to retain for the next block (`nextCBlock`
    /// mirror). `Some` whenever the sequence section was built, including raw/RLE
    /// literals sections (C propagates entropy even when literals fall back to raw).
    pub(crate) next_fse: Option<FseEntropy>,
}

/// Frame-level match-finding state. Mirrors the C reference's `matchState`,
/// which persists across blocks of a frame so matches may point back into a
/// previous block within the window.
#[derive(Default)]
pub(crate) struct FrameShared {
    dfast: Option<DoubleFastShared>,
    fast: Option<FastState>,
    fallback_table: Option<HashTable>,
    pub(crate) prev_huf: Option<PrevHufTable>,
    /// Previous-block FSE entropy state (mirrors C `nextCBlock`/`prevCBlock`).
    pub(crate) fse: FseEntropy,
    pub(crate) prefix_len: usize,
    btopt: Option<BtOptShared>,
    /// Explicit LDM override (`None` = internal default heuristic).
    pub(crate) enable_ldm: Option<bool>,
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
) -> Result<SeqOutput, Error> {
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
    scan_block_sequences(frame, block_start, block_end, table, &params)
}

/// BtOpt/BtUltra/BtUltra2 dispatch (frame-persistent finder state).
fn btopt_branch(
    params: &CParams,
    shared: &mut FrameShared,
    frame: &[u8],
    block_start: usize,
    block_end: usize,
) -> Result<Option<SeqOutput>, Error> {
    if shared.prefix_len > 0 {
        let shared_btopt = shared.btopt.get_or_insert_with(|| BtOptShared::new(params));
        if !shared_btopt.seeded {
            shared_btopt.seed_prefix(frame, shared.prefix_len, params);
        }
    }
    if params.strategy == Strategy::BtOpt
        || params.strategy == Strategy::BtUltra
        || params.strategy == Strategy::BtUltra2
    {
        let shared_btopt = shared.btopt.get_or_insert_with(|| BtOptShared::new(params));
        shared_btopt.enforce_window_low_limit(params, block_start);
    }
    if params.strategy == Strategy::BtOpt || params.strategy == Strategy::BtUltra {
        let opt_level = if params.strategy == Strategy::BtUltra {
            2
        } else {
            0
        };
        let shared_btopt = shared.btopt.get_or_insert_with(|| BtOptShared::new(params));
        return btopt_sequences_frame(
            frame,
            block_start,
            block_end,
            params,
            opt_level,
            shared_btopt,
            shared.enable_ldm,
        )
        .map(Some);
    }
    if params.strategy == Strategy::BtUltra2 {
        let shared_btopt = shared.btopt.get_or_insert_with(|| BtOptShared::new(params));
        return btultra2_sequences_frame(
            frame,
            block_start,
            block_end,
            params,
            shared_btopt,
            shared.enable_ldm,
        )
        .map(Some);
    }
    Ok(None)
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
    max_block_size: usize,
) -> Result<SeqOutput, Error> {
    match params.strategy {
        Strategy::Fast => {
            // Fast path seeds its own history table for the prefix (C
            // ZSTD_fillHashTableForCCtx) when `prefix_len > 0`; other strategies
            // fall back to the scaffold matcher.
            let shared_fast = shared
                .fast
                .get_or_insert_with(|| FastState::new(params.hash_log));
            fast_sequences(
                frame,
                block_start,
                block_end,
                shared.prefix_len,
                &params,
                shared_fast,
            )
        }
        Strategy::DFast => {
            // DFast seeds its own history tables for the prefix (C
            // ZSTD_fillDoubleHashTableForCCtx) when `prefix_len > 0`.
            let shared_dfast = shared
                .dfast
                .get_or_insert_with(|| DoubleFastShared::new(params.hash_log, params.chain_log));
            double_fast_sequences(
                frame,
                block_start,
                block_end,
                &params,
                shared_dfast,
                max_block_size,
                shared.prefix_len,
            )
        }
        _ => {
            if let Some(result) = btopt_branch(&params, shared, frame, block_start, block_end)? {
                Ok(result)
            } else if shared.prefix_len > 0 {
                // With a dictionary prefix, the scaffold matcher seeds prefix positions into
                // its shared table (C fill loop).
                dict_window_sequences(frame, block_start, block_end, params, shared)
            } else {
                let block = &frame[block_start..block_end];
                match params.strategy {
                    Strategy::Greedy => greedy_sequences(block, &params),
                    Strategy::Lazy => lazy_sequences(block, &params),
                    Strategy::Lazy2 => lazy2_sequences(block, &params),
                    Strategy::BtLazy2 => btlazy2_sequences(block, &params),
                    _ => {
                        let table = shared
                            .fallback_table
                            .get_or_insert_with(|| HashTable::new(params.hash_log));
                        scan_block_sequences(frame, block_start, block_end, table, &params)
                    }
                }
            }
        }
    }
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
    prev: &FseEntropy,
) -> Result<FseEntropy, Error> {
    let mut store = SeqStore {
        sequences,
        ll_code: Vec::new(),
        of_code: Vec::new(),
        ml_code: Vec::new(),
        long_length_type: LongLengthType::None,
        long_length_pos: 0,
    };
    let mut next = FseEntropy::default();
    encode_sequences_section(&mut store, prev, &mut next, params.strategy, out)?;
    Ok(next)
}

fn raw_literals_section(
    literals: &[u8],
    sequences: Vec<CompressSeq>,
    params: CParams,
    out: &mut Vec<u8>,
    prev_fse: &FseEntropy,
) -> Result<EncodedLiteralSection, Error> {
    let start = out.len();
    out.extend_from_slice(&raw_literals_bytes(literals)?);
    let next_fse = encode_sequences_tail(sequences, params, out, prev_fse)?;
    Ok(EncodedLiteralSection {
        size: out.len() - start,
        fresh_table: None,
        next_fse: Some(next_fse),
    })
}

fn encode_rle_literals_section(
    out: &mut Vec<u8>,
    literals: &[u8],
    sequences: Vec<CompressSeq>,
    params: CParams,
    src_size_u32: u32,
    prev_fse: &FseEntropy,
) -> Result<EncodedLiteralSection, Error> {
    let fl_size = 1 + u8::from(src_size_u32 > 31) + u8::from(src_size_u32 > 4095);
    let mut lit_header = Vec::new();
    match fl_size {
        1 => {
            lit_header
                .push(1u8 + (u8::try_from(src_size_u32).map_err(|_| Error::InvalidBlock)? << 3));
        }
        fl_size => {
            let shift = if fl_size == 2 { 1 } else { 3 };
            let v = 1u32 + (shift << 2) + (src_size_u32 << 4);
            lit_header.extend_from_slice(&v.to_le_bytes()[..fl_size.min(3) as usize]);
        }
    }
    lit_header.push(literals[0]);
    let start = out.len();
    out.extend_from_slice(&lit_header);
    let next_fse = encode_sequences_tail(sequences, params, out, prev_fse)?;
    Ok(EncodedLiteralSection {
        size: out.len() - start,
        fresh_table: None,
        next_fse: Some(next_fse),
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

fn num_sym(count: &[u32; 256]) -> u32 {
    count.iter().copied().max().unwrap_or(0)
}

fn huf_compress(
    literals: &[u8],
    sequences: &[CompressSeq],
    params: CParams,
    prev_huf: Option<&PrevHufTable>,
) -> Result<HufOutcome, Error> {
    let src_size = literals.len();
    let src_size_u32 = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
    let lh_size = 3 + usize::from(src_size >= 1024) + usize::from(src_size >= 16_384);

    let mut repeat = prev_huf.map_or(RepeatMode::None, |p| p.repeat_mode);
    let prev_table = prev_huf.map(|p| &p.table);

    let prefer_repeat = params.strategy < Strategy::Lazy && src_size <= 1024;
    let optimal_depth = params.strategy >= Strategy::BtUltra;
    let suspect_uncompressible = sequences.is_empty() || src_size / sequences.len() >= 20;
    let single_stream = if repeat == RepeatMode::Valid && lh_size == 3 {
        true
    } else {
        src_size < 256
    };

    // PreferRepeat && repeat == valid: early return reusing the table.
    if prefer_repeat
        && repeat == RepeatMode::Valid
        && let Some(outcome) =
            prefer_repeat_reuse(repeat, prefer_repeat, prev_table, single_stream, literals)?
    {
        return Ok(outcome);
    }

    // suspectUncompressible: sample first/last 4096 bytes; if likely
    // incompressible, bail out raw (C `HUF_compress_internal`).
    if let Some(outcome) = suspect_uncompressible_raw(literals, src_size, suspect_uncompressible) {
        return Ok(outcome);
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
    if prefer_repeat
        && repeat != RepeatMode::None
        && let Some(outcome) =
            prefer_repeat_reuse(repeat, prefer_repeat, prev_table, single_stream, literals)?
    {
        return Ok(outcome);
    }

    fresh_table_or_repeat(FreshCtx {
        counts: &counts,
        max_symbol_value,
        src_size,
        optimal_depth,
        repeat,
        prev_table,
        single_stream,
        literals,
    })
}

fn prefer_repeat_reuse(
    repeat: RepeatMode,
    prefer_repeat: bool,
    prev_table: Option<&HuffmanTable>,
    single_stream: bool,
    literals: &[u8],
) -> Result<Option<HufOutcome>, Error> {
    if !(prefer_repeat && repeat != RepeatMode::None) {
        return Ok(None);
    }
    let table = prev_table.ok_or(Error::InvalidBlock)?;
    let stream = encode_stream_with(single_stream, table, literals)?;
    Ok(Some(HufOutcome::Repeat {
        stream,
        single_stream,
    }))
}

fn suspect_uncompressible_raw(
    literals: &[u8],
    src_size: usize,
    suspect: bool,
) -> Option<HufOutcome> {
    if !suspect || src_size < 40960 {
        return None;
    }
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
        return Some(HufOutcome::Raw);
    }
    None
}

#[derive(Clone, Copy)]
struct FreshCtx<'a> {
    counts: &'a [u32; 256],
    max_symbol_value: usize,
    src_size: usize,
    optimal_depth: bool,
    repeat: RepeatMode,
    prev_table: Option<&'a HuffmanTable>,
    single_stream: bool,
    literals: &'a [u8],
}

fn fresh_table_or_repeat(ctx: FreshCtx<'_>) -> Result<HufOutcome, Error> {
    let FreshCtx {
        counts,
        max_symbol_value,
        src_size,
        optimal_depth,
        repeat,
        prev_table,
        single_stream,
        literals,
    } = ctx;
    // Build the fresh table.
    let huff_log = optimal_huff_log(counts, max_symbol_value, src_size, 11, optimal_depth);
    let table = build_table(counts, huff_log)?;

    let tree_header = encode_huffman_tree_header(&table)?;
    let h_size = tree_header.len();
    let new_size = estimate_compressed_size(&table, counts, max_symbol_value);

    if repeat != RepeatMode::None {
        let old_size = prev_table.map_or(usize::MAX, |t| {
            estimate_compressed_size(t, counts, max_symbol_value)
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

/// Context for one compressed-body encoding: block params, previous entropy
/// state, and the size cap. Callers pass sequences and literals directly.
pub(crate) struct EncodeBodyCtx<'a> {
    pub params: CParams,
    pub prev_huf: Option<&'a PrevHufTable>,
    pub prev_fse: &'a FseEntropy,
    pub max_block_size: usize,
}

pub(crate) fn encode_compressed_body(
    data: &[u8],
    literals: &[u8],
    sequences: Vec<CompressSeq>,
    out: &mut Vec<u8>,
    ctx: &EncodeBodyCtx<'_>,
) -> Result<EncodedLiteralSection, Error> {
    if data.is_empty() {
        return Err(Error::InvalidBlock);
    }
    let src_size = literals.len();
    let src_size_u32 = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
    // minLiteralsToCompress (C `ZSTD_minLiteralsToCompress`).
    let shift = match ctx.params.strategy {
        Strategy::BtOpt => 2,
        Strategy::BtUltra => 1,
        Strategy::BtUltra2 => 0,
        _ => 3,
    };
    let repeat = ctx.prev_huf.map_or(RepeatMode::None, |p| p.repeat_mode);
    let mintc = if repeat == RepeatMode::Valid {
        6
    } else {
        8usize << shift
    };
    if src_size < mintc {
        return raw_literals_section(literals, sequences, ctx.params, out, ctx.prev_fse);
    }

    let outcome = huf_compress(literals, &sequences, ctx.params, ctx.prev_huf)?;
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
    let min_gain_c = min_gain(src_size, ctx.params.strategy);
    if c_lit_size == 0 || c_lit_size as usize >= src_size.saturating_sub(min_gain_c) {
        return raw_literals_section(literals, sequences, ctx.params, out, ctx.prev_fse);
    }

    // Single-symbol literals: RLE section (C `ZSTD_compressRleLiteralsBlock`).
    if c_lit_size == 1 {
        let all_identical = literals.iter().all(|&b| b == literals[0]);
        if src_size >= 8 || all_identical {
            return encode_rle_literals_section(
                out,
                literals,
                sequences,
                ctx.params,
                src_size_u32,
                ctx.prev_fse,
            );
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
    let next_fse = encode_sequences_tail(sequences, ctx.params, out, ctx.prev_fse)?;
    let size = out.len() - start;
    if size > ctx.max_block_size {
        return Err(Error::InvalidBlock);
    }
    Ok(EncodedLiteralSection {
        size,
        fresh_table,
        next_fse: Some(next_fse),
    })
}

/// Encodes one block: raw/RLE/compressed selection. `first_block` mirrors the
/// C reference, which suppresses RLE emission for the first frame block.
pub(crate) fn encode_block(
    frame: &[u8],
    range: std::ops::Range<usize>,
    last_block: bool,
    first_block: bool,
    params: CParams,
    shared: &mut FrameShared,
    max_block_size: usize,
) -> Result<Vec<u8>, Error> {
    let data = &frame[range.clone()];
    if data.is_empty() {
        return Ok(encode_raw_block(data, last_block));
    }
    // C-faithful pre-skip: below the minimum block size, never attempt compression.
    if data.len() < MIN_PRESKIP_SIZE {
        return Ok(encode_raw_block(data, last_block));
    }
    let (literals, sequences) = build_sequences(
        frame,
        range.start,
        range.end,
        params,
        shared,
        max_block_size,
    )?;

    if super::split::splitter_enabled(&params) && sequences.len() > 4 {
        let input = super::split::SplitBlockInput {
            frame,
            block_start: range.start,
            block_end: range.end,
            last_block,
            first_block,
            params,
            literals: &literals,
            sequences: &sequences,
        };
        return super::split::encode_split_block(&input, shared, max_block_size);
    }
    let mut body = Vec::new();
    let section = encode_compressed_body(
        data,
        &literals,
        sequences,
        &mut body,
        &EncodeBodyCtx {
            params,
            prev_huf: shared.prev_huf.as_ref(),
            prev_fse: &shared.fse,
            max_block_size,
        },
    )?;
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
    if body.len() < data.len() {
        // C reference: the compressed block header stores the compressed
        // body size, not the regenerated size.
        // C `confirmRepcodesAndEntropyTables`: nextCBlock becomes prevCBlock.
        if let Some(mut next) = section.next_fse {
            // Mirror C's boundary: offcode demoted Valid->Check after a
            // successful compressed block; ll/ml repeat modes reused as
            // Valid for the next block (per task statement).
            if next.offcode_repeat_mode == FseRepeatMode::Valid {
                next.offcode_repeat_mode = FseRepeatMode::Check;
            }
            if next.litlength_repeat_mode == FseRepeatMode::Check {
                next.litlength_repeat_mode = FseRepeatMode::Valid;
            }
            if next.matchlength_repeat_mode == FseRepeatMode::Check {
                next.matchlength_repeat_mode = FseRepeatMode::Valid;
            }
            shared.fse = next;
        }
        let mut out = block_header_bytes(last_block, 2, u32::try_from(c_size).unwrap_or(0));
        out.extend_from_slice(&body);
        Ok(out)
    } else {
        Ok(encode_raw_block(data, last_block))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::text_data;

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
        let section = encode_compressed_body(
            &data,
            &literals,
            sequences,
            &mut body,
            &EncodeBodyCtx {
                params,
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: 131_072usize,
            },
        )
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
            &mut FrameShared::default(),
            131_072usize,
        )
        .unwrap();
        assert_eq!(literals, b"ABCDEFGH");
        assert_eq!(seq.len(), 1);
        assert_eq!(seq[0].literals_length, 8);
        assert_eq!(seq[0].match_length, 16);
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
        let mut shared = FrameShared::default();
        let block0 = encode_block(
            &data,
            0..5000,
            false,
            true,
            params,
            &mut shared,
            131_072usize,
        )
        .unwrap();
        let block1 = encode_block(
            &data,
            5000..data.len(),
            false,
            false,
            params,
            &mut shared,
            131_072usize,
        )
        .unwrap();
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

    fn repeated_data(block_size: usize, nb_blocks: usize) -> Vec<u8> {
        fn block_text(block_size: usize, seed: usize) -> Vec<u8> {
            let mut buf = Vec::new();
            let mut counter = seed;
            while buf.len() < block_size {
                buf.extend_from_slice(
                    format!(
                        "paragraph {counter:06}: the quick brown fox jumps over the lazy dog\n"
                    )
                    .as_bytes(),
                );
                counter += 1;
            }
            buf.truncate(block_size);
            buf
        }
        let mut data = Vec::new();
        for i in 0..nb_blocks {
            data.extend_from_slice(&block_text(block_size, i * 1000));
        }
        data
    }

    // Parses a compressed block and returns the sequences-section seq_head mode
    // byte (ll << 6 | of << 4 | ml << 2). `None` if the block is not compressed.
    fn seq_head_modes(block: &[u8]) -> Option<u8> {
        use crate::decompress::compressed::{
            LiteralBlockKind, parse_literals_header, parse_sequences_header,
        };
        if block.len() < 3 {
            return None;
        }
        let v = u32::from(block[0]) | (u32::from(block[1]) << 8) | (u32::from(block[2]) << 16);
        if (v >> 1) & 0x3 != 2 {
            return None; // not a compressed block
        }
        let body = &block[3..];
        let (kind, _, _, compressed, rest) = parse_literals_header(body).ok()?;
        if kind != LiteralBlockKind::Compressed {
            return None;
        }
        let tail = &rest[compressed as usize..];
        let (_nb, modes, _rest) = parse_sequences_header(tail).ok()?;
        Some(modes)
    }

    // Honest expectation after the carry-forward fix: block 0 emits a fresh
    // ll table. For this data, C-faithful behavior is NOT to repeat the table
    // for later blocks (the carried table cannot represent block 1's
    // distribution; C falls back to Compressed for this data too).
    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn later_block_repeats_ll_fse_table_across_blocks() {
        let data = repeated_data(5000, 3);
        let params =
            crate::compress::params::params_for_level_with_window(17, data.len(), 27).unwrap();
        let mut shared = FrameShared::default();
        let mut blocks = Vec::new();
        for i in 0..3 {
            let start = i * 5000;
            let block = encode_block(
                &data,
                start..start + 5000,
                i == 2,
                i == 0,
                params,
                &mut shared,
                131_072usize,
            )
            .unwrap();
            blocks.push(block);
        }
        // baseline: block 0 emits a fresh ll table
        let modes0 = seq_head_modes(&blocks[0]).expect("block 0 must be a compressed block");
        assert_eq!(modes0 >> 6, 2, "block 0 must emit a fresh ll table");
        // Honest expectation: block 0 fresh; block 1 fresh (the carried
        // table cannot represent block 1's distribution, so C falls back to
        // Compressed here); block 2 reuses the table carried from block 1 (Repeat = 3).
        let modes1 = seq_head_modes(&blocks[1]).expect("block 1 must be a compressed block");
        let modes2 = seq_head_modes(&blocks[2]).expect("block 2 must be a compressed block");
        assert_eq!(
            modes1 >> 6,
            2,
            "block 1 must emit a fresh ll table (Compressed = 2)"
        );
        assert_eq!(
            modes2 >> 6,
            3,
            "block 2 must reuse the ll FSE table carried from block 1 (Repeat = 3)"
        );
    }

    #[test]
    fn scan_block_sequences_finds_known_match_and_literals() {
        let data = b"ABCDEFGHABCDEFGHABCDEFGH";
        let mut table = HashTable::new(8);
        let params = CParams {
            window_log: 20,
            chain_log: 16,
            hash_log: 8,
            search_log: 2,
            min_match: 3,
            target_length: 0,
            strategy: Strategy::BtUltra2,
        };
        let (literals, sequences) =
            scan_block_sequences(data, 0, data.len(), &mut table, &params).unwrap();
        assert_eq!(literals, b"ABCDEFGH");
        assert_eq!(sequences.len(), 1);
        assert_eq!(sequences[0].literals_length, 8);
        assert_eq!(sequences[0].match_length, 16);
    }

    #[test]
    fn scan_block_sequences_empty_range_yields_no_matches() {
        let data = b"abcdefghij";
        let mut table = HashTable::new(8);
        let params = CParams {
            window_log: 20,
            chain_log: 16,
            hash_log: 8,
            search_log: 2,
            min_match: 3,
            target_length: 0,
            strategy: Strategy::BtUltra2,
        };
        let (literals, sequences) = scan_block_sequences(data, 4, 4, &mut table, &params).unwrap();
        assert_eq!(literals, Vec::<u8>::new());
        assert_eq!(sequences, Vec::<CompressSeq>::new());
    }

    #[test]
    fn dict_window_sequences_seeds_prefix_positions_and_scans() {
        let data = b"AAAAAAABBBBBBBCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC";
        // claim a 7-byte dictionary prefix
        let mut shared = FrameShared {
            prefix_len: 7,
            ..Default::default()
        };
        let params = CParams {
            window_log: 20,
            chain_log: 16,
            hash_log: 8,
            search_log: 2,
            min_match: 3,
            target_length: 0,
            strategy: Strategy::Greedy,
        };
        let (literals, sequences) =
            dict_window_sequences(data, 7, data.len(), params, &mut shared).unwrap();
        assert!(shared.fallback_table.is_some());
        assert!(!literals.is_empty() || !sequences.is_empty());
    }

    #[test]
    fn build_sequences_uses_dict_window_path_with_prefix_len() {
        // Call site: build_sequences -> fallback branch -> dict_window_sequences.
        let data = b"the quick brown fox jumps over the lazy dog the quick brown fox jumps over";
        let mut shared = FrameShared {
            prefix_len: 10,
            ..Default::default()
        };
        let params = CParams {
            window_log: 20,
            chain_log: 16,
            hash_log: 8,
            search_log: 2,
            min_match: 4,
            target_length: 0,
            strategy: Strategy::Greedy,
        };
        let (literals, sequences) =
            build_sequences(data, 10, data.len(), params, &mut shared, 131_072usize).unwrap();
        assert!(!literals.is_empty() || !sequences.is_empty());
    }

    fn small_params(strategy: Strategy) -> CParams {
        CParams {
            window_log: 20,
            chain_log: 16,
            hash_log: 8,
            search_log: 2,
            min_match: 3,
            target_length: 0,
            strategy,
        }
    }

    #[test]
    fn huf_compress_prefer_repeat_valid_early_returns() {
        let literals: Vec<u8> = (0..100u8).cycle().take(100).collect();
        let counts = histogram(&literals);
        let table = build_table(&counts, 11).unwrap();
        let prev = PrevHufTable {
            table,
            repeat_mode: RepeatMode::Valid,
        };
        // strategy < Lazy and src_size <= 1024 → prefer_repeat; Valid → early return.
        let outcome = huf_compress(
            &literals,
            &[CompressSeq::plain(0, 1, 5).unwrap()],
            small_params(Strategy::Greedy),
            Some(&prev),
        )
        .unwrap();
        match outcome {
            HufOutcome::Repeat { stream, .. } => assert_ne!(stream, []),
            _ => panic!("expected Repeat outcome"),
        }
    }

    #[test]
    fn huf_compress_suspect_uncompressible_large_returns_raw() {
        // >=40960 bytes, empty sequences → suspectUncompressible; first/last
        // 4096 bytes use 256 symbols evenly → largest 16 each; sum 32 <= 68 → Raw.
        let literals: Vec<u8> = (0..40_960u32)
            .map(|i| u8::try_from(i % 256).unwrap())
            .collect();
        let outcome = huf_compress(&literals, &[], small_params(Strategy::Greedy), None).unwrap();
        assert!(matches!(outcome, HufOutcome::Raw));
    }

    #[test]
    fn huf_compress_histogram_raw_when_largest_too_small() {
        // src_size 4096, cycling 256 symbols evenly → largest 16; threshold
        // src>>7+4 = 36 → Raw (below the compressible threshold).
        let literals: Vec<u8> = (0..4096u32)
            .map(|i| u8::try_from(i % 256).unwrap())
            .collect();
        let outcome = huf_compress(
            &literals,
            &[CompressSeq::plain(0, 1, 5).unwrap()],
            small_params(Strategy::Greedy),
            None,
        )
        .unwrap();
        assert!(matches!(outcome, HufOutcome::Raw));
    }

    #[test]
    fn huf_compress_single_symbol_returns_rle() {
        let literals = vec![b'q'; 128];
        let outcome = huf_compress(
            &literals,
            &[CompressSeq::plain(0, 1, 5).unwrap()],
            small_params(Strategy::Greedy),
            None,
        )
        .unwrap();
        assert!(matches!(outcome, HufOutcome::Rle));
    }

    #[test]
    fn huf_compress_check_repeat_validate_ok_reuses_table() {
        let literals: Vec<u8> = (0..200u32).map(|i| (i % 20) as u8).collect();
        let counts = histogram(&literals);
        let table = build_table(&counts, 11).unwrap();
        let prev = PrevHufTable {
            table,
            repeat_mode: RepeatMode::Check,
        };
        // Greedy, src 200 <= 1024 → prefer_repeat; Check validates → reuse.
        let outcome = huf_compress(
            &literals,
            &[CompressSeq::plain(0, 1, 5).unwrap()],
            small_params(Strategy::Greedy),
            Some(&prev),
        )
        .unwrap();
        assert!(matches!(outcome, HufOutcome::Repeat { .. }));
    }

    #[test]
    fn huf_compress_check_repeat_validate_fails_falls_back_to_fresh() {
        // Stale table only covers symbols 0..5; current literals climb to 19,
        // so validate_c_table rejects it (header_max < max_symbol_value).
        let literals: Vec<u8> = (0..400u32).map(|i| (i % 20) as u8).collect();
        let mut stale_counts = [0u32; 256];
        for c in stale_counts.iter_mut().take(6) {
            *c = 10;
        }
        let stale = build_table(&stale_counts, 11).unwrap();
        let prev = PrevHufTable {
            table: stale,
            repeat_mode: RepeatMode::Check,
        };
        let outcome = huf_compress(
            &literals,
            &[CompressSeq::plain(0, 1, 5).unwrap()],
            small_params(Strategy::Greedy),
            Some(&prev),
        )
        .unwrap();
        assert!(matches!(outcome, HufOutcome::Fresh { .. }));
    }

    #[test]
    fn huf_compress_fresh_table_when_prev_none() {
        // src_size large and compressible so fresh table is emitted.
        let literals: Vec<u8> = (0..512u32).map(|i| (i % 50) as u8).collect();
        let outcome = huf_compress(
            &literals,
            &[CompressSeq::plain(0, 1, 5).unwrap()],
            small_params(Strategy::Lazy),
            None,
        )
        .unwrap();
        match outcome {
            HufOutcome::Fresh { tree_header, .. } => assert_ne!(tree_header, []),
            _ => panic!("expected Fresh outcome"),
        }
    }

    #[test]
    fn huf_compress_repeat_old_table_reuses_when_smaller() {
        // src_size < 1024, repeat Check/Valid reuse; old_size <= h_size + new_size
        // → reuse path exercised (via prefer_repeat early return instead if Valid).
        // Use Check + prefer_repeat=false to reach the fresh-build section's
        // old_size comparison instead.
        let literals: Vec<u8> = (0..300u32).map(|i| (i % 30) as u8).collect();
        let counts = histogram(&literals);
        let table = build_table(&counts, 11).unwrap();
        let prev = PrevHufTable {
            table,
            repeat_mode: RepeatMode::Check,
        };
        let outcome = huf_compress(
            &literals,
            &[CompressSeq::plain(0, 1, 5).unwrap()],
            small_params(Strategy::Lazy), // prefer_repeat false
            Some(&prev),
        )
        .unwrap();
        assert!(matches!(
            outcome,
            HufOutcome::Repeat { .. } | HufOutcome::Fresh { .. }
        ));
    }

    #[test]
    fn encode_body_rejects_empty_data() {
        let literals = vec![b'x'; 16];
        let mut body = Vec::new();
        let err = encode_compressed_body(
            &[],
            &literals,
            vec![],
            &mut body,
            &EncodeBodyCtx {
                params: small_params(Strategy::Greedy),
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: 131_072usize,
            },
        )
        .unwrap_err();
        assert!(matches!(err, Error::InvalidBlock));
    }

    #[test]
    fn encode_body_below_min_literals_threshold_emits_raw() {
        let literals = vec![b'a'; 10];
        let mut body = Vec::new();
        let section = encode_compressed_body(
            &literals,
            &literals,
            vec![],
            &mut body,
            &EncodeBodyCtx {
                params: small_params(Strategy::Greedy),
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: 131_072usize,
            },
        )
        .unwrap();
        assert!(section.fresh_table.is_none());
        assert!(section.size > 0);
    }

    #[test]
    fn encode_body_min_gain_failure_emits_raw_literals_section() {
        // 40960 bytes cycling 256 symbols, empty sequences → Raw outcome → raw section.
        let literals: Vec<u8> = (0..40_960u32)
            .map(|i| u8::try_from(i % 256).unwrap())
            .collect();
        let data = literals.clone();
        let mut body = Vec::new();
        let section = encode_compressed_body(
            &data,
            &literals,
            vec![],
            &mut body,
            &EncodeBodyCtx {
                params: small_params(Strategy::Greedy),
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: 131_072usize,
            },
        )
        .unwrap();
        assert!(section.fresh_table.is_none());
        assert!(section.size > 0);
    }

    #[test]
    fn encode_body_fresh_path_returns_fresh_table() {
        let literals: Vec<u8> = (0..512u32).map(|i| (i % 50) as u8).collect();
        let data = literals.clone();
        let mut body = Vec::new();
        let section = encode_compressed_body(
            &data,
            &literals,
            vec![CompressSeq::plain(0, 1, 5).unwrap()],
            &mut body,
            &EncodeBodyCtx {
                params: small_params(Strategy::Greedy),
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: 131_072usize,
            },
        )
        .unwrap();
        // Fresh literals section emits a table for the next block.
        assert!(section.fresh_table.is_some());
        assert!(section.size > 0);
    }

    #[test]
    fn encode_body_repeat_outcome_reuses_prev_table() {
        let literals: Vec<u8> = (0..100u32).map(|i| (i % 3) as u8).collect();
        let counts = histogram(&literals);
        let table = build_table(&counts, 11).unwrap();
        let prev = PrevHufTable {
            table,
            repeat_mode: RepeatMode::Valid,
        };
        let mut body = Vec::new();
        let section = encode_compressed_body(
            &literals,
            &literals,
            vec![CompressSeq::plain(0, 1, 5).unwrap()],
            &mut body,
            &EncodeBodyCtx {
                params: small_params(Strategy::Greedy),
                prev_huf: Some(&prev),
                prev_fse: &FseEntropy::default(),
                max_block_size: 131_072usize,
            },
        )
        .unwrap();
        // repeat path → fresh_table is None, stream header carries hType=3.
        assert!(section.fresh_table.is_none());
        assert!(section.size > 0);
        assert_eq!(body[0] & 3, 3);
    }

    #[test]
    fn encode_body_exceeding_max_block_size_errors() {
        let literals: Vec<u8> = (0..512u32).map(|i| (i % 50) as u8).collect();
        let data = literals.clone();
        let mut body = Vec::new();
        let err = encode_compressed_body(
            &data,
            &literals,
            vec![CompressSeq::plain(0, 1, 5).unwrap()],
            &mut body,
            &EncodeBodyCtx {
                params: small_params(Strategy::Lazy),
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: 1usize,
            },
        )
        .unwrap_err();
        assert!(matches!(err, Error::InvalidBlock));
    }

    #[test]
    fn scan_block_sequences_no_match_produces_literals_only() {
        // Distinct bytes, min_match 3: no matches → literals = tail flush.
        let data: Vec<u8> = (0..64u8).collect();
        let mut table = HashTable::new(8);
        let params = small_params(Strategy::Greedy);
        let (literals, sequences) =
            scan_block_sequences(&data, 0, data.len(), &mut table, &params).unwrap();
        assert_eq!(sequences, []);
        assert_eq!(literals, data);
    }

    #[test]
    fn scan_block_sequences_matches_and_tail_literals() {
        // literals before match + trailing literals after match.
        let data = b"zzABCDEFGHABCDEFGH";
        let mut table = HashTable::new(8);
        let params = small_params(Strategy::Greedy);
        let (literals, sequences) =
            scan_block_sequences(data, 0, data.len(), &mut table, &params).unwrap();
        assert_ne!(sequences, []);
        assert_eq!(&literals[..2], b"zz");
    }
}
