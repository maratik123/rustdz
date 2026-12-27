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
    CompressSeq, FseEntropy, RepeatMode, demote_offcode_repeat_mode, encode_sequences_section,
};
use crate::common::RepStartType;
use crate::compress::ldm::RawSeqStore;
use crate::compress::params::resolve_row_match_finder;
use crate::compress::strategy::btlazy2::btlazy2_sequences;
use crate::compress::strategy::btopt_sequences::{
    BtOptShared, btopt_sequences_frame, btultra2_sequences_frame,
};
use crate::compress::strategy::double_fast::{DoubleFastShared, double_fast_sequences};
use crate::compress::strategy::fast::{FastState, fast_sequences};
use crate::compress::strategy::greedy::greedy_sequences;
use crate::compress::strategy::greedy_row::{FIRST_HASH_SALT, greedy_row_sequences};
use crate::compress::strategy::lazy::lazy_sequences;
use crate::compress::strategy::lazy_row::{lazy_row_sequences, lazy2_row_sequences};
use crate::compress::strategy::lazy2::lazy2_sequences;
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::{CompressWorkspace, EntropyScratch, MatchFinderScratch, SequenceScratch};
pub(crate) use superblock::{TargetCblockCtx, TargetCblockFlags, target_cblock_encode_block};

pub(crate) mod superblock;

/// Default `maxBlockSize` (C reference: `ZSTD_BLOCKSIZE_MAX`) — used when the
/// caller does not provide a `maxBlockSize` config value.
pub(crate) const DEFAULT_MAX_BLOCK_SIZE: usize = 131_072usize;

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
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let window_size = 1usize << params.window_log.get();
    let mut pending_start = block_start;
    let mut pos = block_start;
    while pos < block_end {
        let hash = hash_ptr(&frame[pos..], params.hash_log.get(), params.min_match);
        let min_match = params.min_match as usize;
        let match_found = longest_match(
            frame,
            table,
            pos,
            window_size,
            min_match,
            params.hash_log.get(),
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
    Ok(())
}

/// Maximum regenerated size of a single block (C reference:
/// `MIN(maxBlockSize, 1 << windowLog)`). `config_max` is the caller-provided
/// `maxBlockSize` (C reference resolves 0 to the default of 128 KiB).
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

/// Literal section header: 2 bits kind (2 = compressed), 2 bits `size_format`
/// (0 = 1-stream, 1 = 4-stream, 2 = 14-bit, 3 = 18-bit), then regenerated and
/// compressed sizes in LSB-first order (matching the parser).
///
/// Raw literals section (C `ZSTD_noCompressLiterals`): kind=0, `size_format`
/// encodes the field width (1 byte: kind 2 bits + size 5 bits; 2 bytes: 12-bit;
/// 4 bytes: 20-bit), then the literals are stored verbatim.
pub(crate) fn write_raw_literals(out: &mut Vec<u8>, literals: &[u8]) -> Result<(), Error> {
    let src = literals.len();
    let fl_size = 1 + u8::from(src > 31) + u8::from(src > 4095);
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
    Ok(())
}
pub(crate) fn literals_header_bytes(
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
/// Writes into `scratch.huf_header_buf`.
pub(crate) fn encode_huffman_tree_header(
    table: &HuffmanTable,
    scratch: &mut EntropyScratch,
) -> Result<(), Error> {
    write_header(table, 131_072, scratch)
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
pub(crate) struct FrameShared {
    /// Matchfinder-owned tables, literals, sequences and scratch buffers.
    pub(crate) matcher: MatchFinderScratch,
    /// External per-job LDM sequence store (MT path): when set, LDM generation
    /// is skipped inside btopt/btultra2 and this store is consumed instead.
    pub(crate) fallback_table: Option<HashTable>,
    pub(crate) prev_huf: Option<PrevHufTable>,
    /// Previous-block FSE entropy state (mirrors C `nextCBlock`/`prevCBlock`).
    pub(crate) fse: FseEntropy,
    /// Previous-block repcodes (mirrors C `nextCBlock`/`prevCBlock` rep).
    pub(crate) prev_rep: RepStartType,
    pub(crate) prefix_len: usize,
    /// Prefix is a real dictionary (first job), not a contiguous MT overlap
    /// prefix: C's `dictLimit` then points at the first content position.
    pub(crate) dict_prefix: bool,
    pub(crate) btopt: Option<BtOptShared>,
    /// Explicit LDM override (`None` = internal default heuristic).
    pub(crate) enable_ldm: Option<bool>,
    /// Wrapper-owned rep history for the non-opt LDM path (persisted across blocks).
    pub(crate) ldm_rep: RepStartType,
    /// Wrapper-owned next-table-update position for the non-opt LDM path.
    pub(crate) ldm_next_to_update: usize,
    /// Wrapper-owned rep history for the plain row matchfinder (persisted across blocks;
    /// mirrors C `nextCBlock->rep`).
    pub(crate) row_rep: RepStartType,
    /// Wrapper-owned next-table-update position for the plain row matchfinder
    /// (persisted across blocks; mirrors C `matchState.nextToUpdate`).
    pub(crate) row_next_to_update: usize,
    /// Row matchfinder hash salt (persisted across blocks; mirrors C
    /// `matchState.hashSalt`, constant within a job — C advances it only
    /// on a `CCtx` reset, so a fresh job starts at `FIRST_HASH_SALT`).
    pub(crate) row_hash_salt: u64,
    /// Row matchfinder accumulated hash-salt entropy (persisted across
    /// blocks; mirrors C `matchState.hashSaltEntropy`).
    pub(crate) row_hash_salt_entropy: u32,
    /// Flags-only fast/dfast state (tables live in `matcher`).
    pub(crate) fast: FastState,
    pub(crate) dfast: DoubleFastShared,
    /// Explicit LDM parameter overrides (`None` = derived from `CParams`).
    pub(crate) ldm_overrides: crate::compress::params::LdmOverrides,
    /// Persistent LDM hash state for the single-thread non-opt path (one
    /// `LdState` per job, mirroring C `zc->ldmState`; lazily created on the
    /// first LDM block of a job).
    pub(crate) ldm_state: Option<crate::compress::ldm::LdState>,
}

impl Default for FrameShared {
    fn default() -> Self {
        Self {
            matcher: MatchFinderScratch::default(),
            fallback_table: None,
            prev_huf: None,
            fse: FseEntropy::default(),
            prev_rep: [0, 0, 0],
            prefix_len: 0,
            dict_prefix: false,
            btopt: None,
            enable_ldm: None,
            ldm_rep: [0, 0, 0],
            ldm_next_to_update: 0,
            row_rep: [0, 0, 0],
            row_next_to_update: 0,
            row_hash_salt: FIRST_HASH_SALT,
            row_hash_salt_entropy: 0,
            fast: FastState::default(),
            dfast: DoubleFastShared::default(),
            ldm_overrides: crate::compress::params::LdmOverrides::default(),
            ldm_state: None,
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
) -> Result<(), Error> {
    let window_size = 1usize << params.window_log.get();
    let table = shared.fallback_table.get_or_insert_with(|| {
        let mut t = HashTable::new(params.hash_log.get());
        let begin = block_start.saturating_sub(window_size);
        let min_match = params.min_match as usize;
        for pos in begin..block_start {
            if pos + min_match > frame.len() {
                break;
            }
            let h = hash_ptr(&frame[pos..], params.hash_log.get(), params.min_match);
            t.insert(h, u32::try_from(pos).unwrap_or(u32::MAX));
        }
        t
    });
    scan_block_sequences(
        frame,
        block_start,
        block_end,
        table,
        &params,
        &mut shared.matcher.literals_buf,
        &mut shared.matcher.seqs,
    )
}

/// BtOpt/BtUltra/BtUltra2 dispatch (frame-persistent finder state).
/// Returns `true` when the block was handled (outputs live in `matcher`).
fn btopt_branch(
    params: &CParams,
    shared: &mut FrameShared,
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    external_seqs: Option<&mut RawSeqStore>,
) -> Result<bool, Error> {
    let prefix_len = shared.prefix_len;
    let dict_prefix = shared.dict_prefix;
    let strategy = params.strategy;
    if prefix_len > 0 {
        let shared_btopt = shared
            .btopt
            .get_or_insert_with(|| BtOptShared::new(params, &shared.ldm_overrides));
        if !shared_btopt.seeded {
            shared_btopt.seed_prefix(frame, prefix_len, params, dict_prefix)?;
        }
    }
    if strategy == Strategy::BtOpt
        || strategy == Strategy::BtUltra
        || strategy == Strategy::BtUltra2
    {
        let shared_btopt = shared
            .btopt
            .get_or_insert_with(|| BtOptShared::new(params, &shared.ldm_overrides));
        shared_btopt.enforce_window_low_limit(params, block_start);
    }
    if strategy == Strategy::BtOpt || strategy == Strategy::BtUltra {
        let opt_level = if strategy == Strategy::BtUltra { 2 } else { 0 };
        let enable_ldm = shared.enable_ldm;
        let shared_btopt = shared
            .btopt
            .get_or_insert_with(|| BtOptShared::new(params, &shared.ldm_overrides));
        btopt_sequences_frame(
            crate::compress::strategy::btopt_sequences::BtoptFrameInput {
                data: frame,
                block_start,
                block_end,
                params,
                opt_level,
                shared: shared_btopt,
                scratch: &mut shared.matcher,
                enable_ldm,
                external_seqs,
                ldm_overrides: shared.ldm_overrides,
            },
        )?;
        return Ok(true);
    }
    if strategy == Strategy::BtUltra2 {
        let enable_ldm = shared.enable_ldm;
        let shared_btopt = shared
            .btopt
            .get_or_insert_with(|| BtOptShared::new(params, &shared.ldm_overrides));
        btultra2_sequences_frame(
            crate::compress::strategy::btopt_sequences::BtUltra2FrameInput {
                data: frame,
                block_start,
                block_end,
                params,
                shared: shared_btopt,
                scratch: &mut shared.matcher,
                enable_ldm,
                external_seqs,
                ldm_overrides: shared.ldm_overrides,
            },
        )?;
        return Ok(true);
    }
    Ok(false)
}

/// Pipeline context for one block's sequence construction: frame window, block
/// range, per-call matcher scratch, workspace, size cap and the MT external
/// seq store.
pub(crate) struct BlockPipelineCtx<'a> {
    pub frame: &'a [u8],
    pub block_start: usize,
    pub block_end: usize,
    pub params: CParams,
    pub shared: &'a mut FrameShared,
    pub workspace: &'a mut CompressWorkspace,
    pub max_block_size: usize,
    pub external_seqs: Option<&'a mut RawSeqStore>,
}

/// Fast path seeds its own history table for the prefix (C `ZSTD_fillHashTableForCCtx`)
/// when `prefix_len > 0`; other strategies fall back to the scaffold matcher.
fn fast_arm(ctx: &mut BlockPipelineCtx<'_>) -> Result<(), Error> {
    let params = ctx.params;
    let prefix_len = ctx.shared.prefix_len;
    let shared = &mut *ctx.shared;
    fast_sequences(
        crate::compress::strategy::fast::FastSegmentInput {
            frame: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            prefix_len,
            params: &params,
            table: &mut shared.matcher.hash_fast,
            state: &mut shared.fast,
        },
        &mut shared.matcher.literals_buf,
        &mut shared.matcher.seqs,
    )
}

/// `DFast` seeds its own history tables for the prefix (C `ZSTD_fillDoubleHashTableForCCtx`)
/// when `prefix_len > 0`.
fn dfast_arm(ctx: &mut BlockPipelineCtx<'_>) -> Result<(), Error> {
    let params = ctx.params;
    let prefix_len = ctx.shared.prefix_len;
    let shared = &mut *ctx.shared;
    // Plain path: one call per whole block, so `block_start == prefix_len`
    // is the per-block first-block flag (first block of the job starts at
    // `prefix_len` in the frame loop). The probe also needs the entropy
    // tables `finish_compressed` will use for this block.
    let first_block = ctx.block_start == prefix_len;
    double_fast_sequences(
        crate::compress::strategy::double_fast::DoubleFastSegmentInput {
            data: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            prefix_len,
            params: &params,
            long_table: &mut shared.matcher.hash_long,
            small_table: &mut shared.matcher.hash_small,
            shared: &mut shared.dfast,
            max_block_size: ctx.max_block_size,
            entropy: &mut ctx.workspace.entropy,
            seq_scratch: &mut ctx.workspace.sequences,
            probe_body: &mut ctx.workspace.block.probe_body,
            prev_huf: shared.prev_huf.as_ref(),
            prev_fse: &shared.fse,
            first_block,
        },
        &mut shared.matcher.literals_buf,
        &mut shared.matcher.seqs,
    )
}

/// Row-based matchfinder dispatch (Greedy/Lazy/Lazy2), 6.8.8.7d/8d: absolute
/// `frame`, absolute `seg_start`/`seg_end`, tables persisted per job.
struct RowDispatchArgs<'a> {
    params: CParams,
    prefix_len: usize,
    matcher: &'a mut MatchFinderScratch,
    frame: &'a [u8],
    block_start: usize,
    block_end: usize,
    shared_next_to_update: &'a mut usize,
    rep: &'a mut [u32; 3],
    hash_salt: &'a mut u64,
    hash_salt_entropy: &'a mut u32,
}

fn row_dispatch(args: RowDispatchArgs<'_>) -> Result<(), Error> {
    let RowDispatchArgs {
        params,
        prefix_len,
        matcher,
        frame,
        block_start,
        block_end,
        shared_next_to_update,
        rep,
        hash_salt,
        hash_salt_entropy,
    } = args;
    let strategy = params.strategy;
    match strategy {
        Strategy::Greedy => greedy_row_sequences(
            crate::compress::strategy::RowSegmentInput {
                frame,
                start: block_start,
                end: block_end,
                prefix_len,
                rep: &mut *rep,
                next_to_update: shared_next_to_update,
                params: &params,
                hash_table: &mut matcher.hash_table,
                tag_table: &mut matcher.tag_table,
                hash_cache: &mut matcher.hash_cache,
                hash_salt,
                hash_salt_entropy,
            },
            &mut matcher.literals_buf,
            &mut matcher.seqs,
        )?,
        Strategy::Lazy => lazy_row_sequences(
            crate::compress::strategy::RowSegmentInput {
                frame,
                start: block_start,
                end: block_end,
                prefix_len,
                rep: &mut *rep,
                next_to_update: shared_next_to_update,
                params: &params,
                hash_table: &mut matcher.hash_table,
                tag_table: &mut matcher.tag_table,
                hash_cache: &mut matcher.hash_cache,
                hash_salt,
                hash_salt_entropy,
            },
            &mut matcher.literals_buf,
            &mut matcher.seqs,
        )?,
        Strategy::Lazy2 => lazy2_row_sequences(
            crate::compress::strategy::RowSegmentInput {
                frame,
                start: block_start,
                end: block_end,
                prefix_len,
                rep: &mut *rep,
                next_to_update: shared_next_to_update,
                params: &params,
                hash_table: &mut matcher.hash_table,
                tag_table: &mut matcher.tag_table,
                hash_cache: &mut matcher.hash_cache,
                hash_salt,
                hash_salt_entropy,
            },
            &mut matcher.literals_buf,
            &mut matcher.seqs,
        )?,
        _ => unreachable!("btlazy2 is column-only (row matchfinder not supported)"),
    }
    Ok(())
}

/// Column-based matchfinder dispatch for the non-opt plain path.
struct ColumnSegmentCtx<'a> {
    rep: &'a mut [u32; 3],
    next_to_update: &'a mut usize,
    hash_table: &'a mut Vec<u32>,
    chain_table: &'a mut Vec<u32>,
    literals_buf: &'a mut Vec<u8>,
    seqs: &'a mut Vec<CompressSeq>,
}

fn run_column_segment(
    strategy: Strategy,
    block: &[u8],
    prefix_len: usize,
    params: &CParams,
    ctx: &mut ColumnSegmentCtx<'_>,
) -> Result<(), Error> {
    let input = crate::compress::strategy::ColumnSegmentInput {
        frame: block,
        start: 0,
        end: block.len(),
        prefix_len,
        rep: &mut *ctx.rep,
        next_to_update: &mut *ctx.next_to_update,
        params,
        hash_table: &mut *ctx.hash_table,
        chain_table: &mut *ctx.chain_table,
    };
    match strategy {
        Strategy::Greedy => greedy_sequences(input, &mut *ctx.literals_buf, &mut *ctx.seqs),
        Strategy::Lazy => lazy_sequences(input, &mut *ctx.literals_buf, &mut *ctx.seqs),
        Strategy::Lazy2 => lazy2_sequences(input, &mut *ctx.literals_buf, &mut *ctx.seqs),
        Strategy::BtLazy2 => btlazy2_sequences(input, &mut *ctx.literals_buf, &mut *ctx.seqs),
        _ => unreachable!("caller only invokes greedy/lazy/lazy2/btlazy2"),
    }
}

fn column_dispatch(
    params: CParams,
    shared: &mut FrameShared,
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    shared_next_to_update: &mut usize,
    rep: &mut [u32; 3],
) -> Result<(), Error> {
    let prefix_len = shared.prefix_len;
    let block = &frame[block_start..block_end];
    let strategy = params.strategy;
    match strategy {
        Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2 | Strategy::BtLazy2 => {
            let mut ctx = ColumnSegmentCtx {
                rep: &mut *rep,
                next_to_update: shared_next_to_update,
                hash_table: &mut shared.matcher.hash_table,
                chain_table: &mut shared.matcher.chain_table,
                literals_buf: &mut shared.matcher.literals_buf,
                seqs: &mut shared.matcher.seqs,
            };
            run_column_segment(strategy, block, prefix_len, &params, &mut ctx)
        }
        _ => {
            let table = shared
                .fallback_table
                .get_or_insert_with(|| HashTable::new(params.hash_log.get()));
            scan_block_sequences(
                frame,
                block_start,
                block_end,
                table,
                &params,
                &mut shared.matcher.literals_buf,
                &mut shared.matcher.seqs,
            )
        }
    }
}

/// Plain-path dispatch: btopt branch, dict-window scaffold (prefix), row or
/// column matchfinder, or the fallback scan.
fn plain_arm(ctx: &mut BlockPipelineCtx<'_>) -> Result<(), Error> {
    if btopt_branch(
        &ctx.params,
        &mut *ctx.shared,
        ctx.frame,
        ctx.block_start,
        ctx.block_end,
        ctx.external_seqs.as_deref_mut(),
    )? {
        return Ok(());
    }
    if ctx.shared.prefix_len > 0 {
        // With a dictionary prefix, the scaffold matcher seeds prefix positions into
        // its shared table (C fill loop).
        return dict_window_sequences(
            ctx.frame,
            ctx.block_start,
            ctx.block_end,
            ctx.params,
            &mut *ctx.shared,
        );
    }
    let params = ctx.params;
    let shared = &mut *ctx.shared;
    // Row-based matchfinder (Greedy/Lazy/Lazy2): absolute frame, absolute
    // seg_start/seg_end, tables persisted per job, rep/next_to_update
    // persisted across blocks (mirrors C matchState).
    let row_enabled =
        resolve_row_match_finder(None, params.strategy, u32::from(params.window_log.get()));
    if row_enabled
        && matches!(
            params.strategy,
            Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2
        )
    {
        let FrameShared {
            prefix_len,
            matcher,
            row_rep,
            row_next_to_update,
            row_hash_salt,
            row_hash_salt_entropy,
            ..
        } = shared;
        // C block loop (zstd_compress.c:4604): clamp the table-update position
        // to the window low limit.
        let curr = ctx.block_start;
        let max_dist = 1usize << params.window_log.get();
        if curr > max_dist {
            let new_low = curr - max_dist;
            if *row_next_to_update < new_low {
                *row_next_to_update = new_low;
            }
        }
        // C (zstd_compress.c:3262-3266): limit table updates to the last
        // 384 positions before the block start.
        if curr > *row_next_to_update + 384 {
            *row_next_to_update = curr - (192usize).min(curr - *row_next_to_update - 384);
        }
        return row_dispatch(RowDispatchArgs {
            params,
            prefix_len: *prefix_len,
            matcher,
            frame: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            shared_next_to_update: row_next_to_update,
            rep: row_rep,
            hash_salt: row_hash_salt,
            hash_salt_entropy: row_hash_salt_entropy,
        });
    }
    // Column path keeps per-call semantics (tables cleared, rep/next_to_update
    // restart from the block start).
    let mut shared_next_to_update = 0usize;
    let mut rep = [1u32, 4, 8];
    shared.matcher.hash_table.clear();
    shared.matcher.chain_table.clear();
    column_dispatch(
        params,
        shared,
        ctx.frame,
        ctx.block_start,
        ctx.block_end,
        &mut shared_next_to_update,
        &mut rep,
    )
}

/// Builds the matching-finding sequences and literals for the block
/// `frame[block_start..block_end]`. Matches may point back into earlier blocks
/// of the same frame (absolute positions).
pub(crate) fn build_sequences(ctx: BlockPipelineCtx<'_>) -> Result<(), Error> {
    let mut ctx = ctx;
    ctx.shared.matcher.clear_outputs();
    let prefix_len = ctx.shared.prefix_len;
    let _ = prefix_len;
    // Non-opt LDM path: when the worker is handed a per-job external sequence
    // store (MT multi-job path), consume it instead of re-generating sequences.
    if let Some(seqs) = &mut ctx.external_seqs
        && matches!(
            ctx.params.strategy,
            Strategy::Fast
                | Strategy::DFast
                | Strategy::Greedy
                | Strategy::Lazy
                | Strategy::Lazy2
                | Strategy::BtLazy2
        )
    {
        crate::compress::ldm::ldm_block_compress(crate::compress::ldm::LdmBlockCtx {
            frame: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            params: &ctx.params,
            shared: &mut *ctx.shared,
            workspace: &mut *ctx.workspace,
            max_block_size: ctx.max_block_size,
            external_seqs: seqs,
        })?;
        return Ok(());
    }
    // Single-thread LDM: no per-job external store is handed in, so generate
    // this block's LDM sequences (C `ZSTD_buildSeqStore`) and consume them
    // through the same wrapper.
    if ctx.shared.prefix_len == 0
        && matches!(
            ctx.params.strategy,
            Strategy::Fast
                | Strategy::DFast
                | Strategy::Greedy
                | Strategy::Lazy
                | Strategy::Lazy2
                | Strategy::BtLazy2
        )
        && ctx.shared.enable_ldm.unwrap_or_else(|| {
            crate::compress::ldm::resolve_enable_ldm(
                ctx.params.strategy,
                u32::from(ctx.params.window_log.get()),
            )
        })
    {
        let mut store = crate::compress::ldm::ldm_store_for_block(
            &mut *ctx.shared,
            ctx.frame,
            ctx.block_start,
            ctx.block_end,
            &ctx.params,
        )?;
        crate::compress::ldm::ldm_block_compress(crate::compress::ldm::LdmBlockCtx {
            frame: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            params: &ctx.params,
            shared: &mut *ctx.shared,
            workspace: &mut *ctx.workspace,
            max_block_size: ctx.max_block_size,
            external_seqs: &mut store,
        })?;
        return Ok(());
    }
    match ctx.params.strategy {
        Strategy::Fast => fast_arm(&mut ctx)?,
        Strategy::DFast => dfast_arm(&mut ctx)?,
        _ => plain_arm(&mut ctx)?,
    }
    Ok(())
}

fn restore_row_state(
    shared: &mut FrameShared,
    saved_row_rep: [u32; 3],
    saved_next_to_update: usize,
) {
    shared.row_rep = saved_row_rep;
    shared.row_next_to_update = saved_next_to_update;
    demote_offcode_repeat_mode(&mut shared.fse);
}

fn raw_fallback(
    shared: &mut FrameShared,
    saved_row_rep: [u32; 3],
    saved_next_to_update: usize,
    data: &[u8],
    last_block: bool,
) -> Vec<u8> {
    restore_row_state(shared, saved_row_rep, saved_next_to_update);
    encode_raw_block(data, last_block)
}

/// Encodes a compressed block body: literals section (tree header + stream) +
/// sequences section (nbSeq header + seqHead + per-type table bodies + bitstream).
///
/// Errors when the literals histogram cannot be tabled (e.g. a single symbol),
/// which the caller falls back to raw.
/// C reference: single-symbol literals emit the `set_rle` literals section
/// (`ZSTD_compressRleLiteralsBlock`) instead of a Huffman table.
fn encode_sequences_tail(
    sequences: &[CompressSeq],
    params: CParams,
    out: &mut Vec<u8>,
    prev: &FseEntropy,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) -> Result<FseEntropy, Error> {
    {
        let store = &mut seq_scratch.seq_store;
        store.clear_keep_capacity();
        store.sequences.clear();
        store.sequences.extend_from_slice(sequences);
    }
    let mut next = FseEntropy::default();
    encode_sequences_section(
        &mut seq_scratch.seq_store,
        prev,
        &mut next,
        params.strategy,
        out,
        entropy,
    )?;
    Ok(next)
}

fn raw_literals_section(
    literals: &[u8],
    sequences: &[CompressSeq],
    params: CParams,
    out: &mut Vec<u8>,
    prev_fse: &FseEntropy,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) -> Result<EncodedLiteralSection, Error> {
    let start = out.len();
    write_raw_literals(out, literals)?;
    let next_fse = encode_sequences_tail(sequences, params, out, prev_fse, entropy, seq_scratch)?;
    Ok(EncodedLiteralSection {
        size: out.len() - start,
        fresh_table: None,
        next_fse: Some(next_fse),
    })
}

/// Inputs for the RLE literals section (single-symbol literals path).
struct RleLiteralSectionInput<'a> {
    out: &'a mut Vec<u8>,
    literals: &'a [u8],
    sequences: &'a [CompressSeq],
    params: CParams,
    src_size_u32: u32,
    prev_fse: &'a FseEntropy,
    entropy: &'a mut EntropyScratch,
    seq_scratch: &'a mut SequenceScratch,
}

fn encode_rle_literals_section(
    input: RleLiteralSectionInput<'_>,
) -> Result<EncodedLiteralSection, Error> {
    let RleLiteralSectionInput {
        out,
        literals,
        sequences,
        params,
        src_size_u32,
        prev_fse,
        entropy,
        seq_scratch,
    } = input;
    let fl_size = 1 + u8::from(src_size_u32 > 31) + u8::from(src_size_u32 > 4095);
    let start = out.len();
    match fl_size {
        1 => {
            out.push(1u8 + (u8::try_from(src_size_u32).map_err(|_| Error::InvalidBlock)? << 3));
        }
        fl_size => {
            let shift = if fl_size == 2 { 1 } else { 3 };
            let v = 1u32 + (shift << 2) + (src_size_u32 << 4);
            out.extend_from_slice(&v.to_le_bytes()[..fl_size.min(3) as usize]);
        }
    }
    out.push(literals[0]);
    let next_fse = encode_sequences_tail(sequences, params, out, prev_fse, entropy, seq_scratch)?;
    Ok(EncodedLiteralSection {
        size: out.len() - start,
        fresh_table: None,
        next_fse: Some(next_fse),
    })
}

pub(crate) fn encode_stream_with(
    single_stream: bool,
    table: &HuffmanTable,
    symbols: &[u8],
    entropy: &mut EntropyScratch,
) -> Result<(), Error> {
    if single_stream {
        encode_stream(table, symbols, &mut entropy.huf_stream_buf)
    } else {
        encode_stream_4(table, symbols, entropy)
    }
}

/// Heuristic outcome of the literals compression pass (mirrors
/// `HUF_compress_internal`): the stream length (bytes, written into the scratch
/// buffer by the caller) and a raw/RLE decision, or the fresh table retained
/// for the next block.
enum HufOutcome {
    /// Raw literals section (no stream).
    Raw,
    /// Single-symbol literals: RLE section.
    Rle,
    /// Reused previous table (hType=3); stream written into `entropy.huf_stream_buf`.
    Repeat {
        stream_len: usize,
        single_stream: bool,
    },
    /// Fresh table (hType=2); stream written into `entropy.huf_stream_buf` and the
    /// tree header into `entropy.huf_header_buf`.
    Fresh {
        table: Box<HuffmanTable>,
        stream_len: usize,
        tree_header_len: usize,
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
    entropy: &mut EntropyScratch,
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
        && let Some(outcome) = prefer_repeat_reuse(
            repeat,
            prefer_repeat,
            prev_table,
            single_stream,
            literals,
            entropy,
        )?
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
        && let Some(outcome) = prefer_repeat_reuse(
            repeat,
            prefer_repeat,
            prev_table,
            single_stream,
            literals,
            entropy,
        )?
    {
        return Ok(outcome);
    }

    fresh_table_or_repeat(
        FreshCtx {
            counts: &counts,
            max_symbol_value,
            src_size,
            optimal_depth,
            repeat,
            prev_table,
            single_stream,
            literals,
        },
        entropy,
    )
}

fn prefer_repeat_reuse(
    repeat: RepeatMode,
    prefer_repeat: bool,
    prev_table: Option<&HuffmanTable>,
    single_stream: bool,
    literals: &[u8],
    entropy: &mut EntropyScratch,
) -> Result<Option<HufOutcome>, Error> {
    if !(prefer_repeat && repeat != RepeatMode::None) {
        return Ok(None);
    }
    let table = prev_table.ok_or(Error::InvalidBlock)?;
    encode_stream_with(single_stream, table, literals, entropy)?;
    Ok(Some(HufOutcome::Repeat {
        stream_len: entropy.huf_stream_buf.len(),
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
    let first = histogram(&literals[..4096]);
    let last = histogram(&literals[src_size - 4096..]);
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

fn fresh_table_or_repeat(
    ctx: FreshCtx<'_>,
    entropy: &mut EntropyScratch,
) -> Result<HufOutcome, Error> {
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
    let huff_log = optimal_huff_log(
        counts,
        max_symbol_value,
        src_size,
        11,
        optimal_depth,
        entropy,
    );
    let table = build_table(counts, huff_log)?;

    encode_huffman_tree_header(&table, entropy)?;
    let h_size = entropy.huf_header_buf.len();
    let new_size = estimate_compressed_size(&table, counts, max_symbol_value);

    if repeat != RepeatMode::None {
        let old_size = prev_table.map_or(usize::MAX, |t| {
            estimate_compressed_size(t, counts, max_symbol_value)
        });
        if old_size <= h_size + new_size || h_size + 12 >= src_size {
            let table = prev_table.ok_or(Error::InvalidBlock)?;
            encode_stream_with(single_stream, table, literals, entropy)?;
            return Ok(HufOutcome::Repeat {
                stream_len: entropy.huf_stream_buf.len(),
                single_stream,
            });
        }
    }

    // Fresh table: write header into the stream buffer, then encode.
    if h_size + 12 >= src_size {
        return Ok(HufOutcome::Raw);
    }
    encode_stream_with(single_stream, &table, literals, entropy)?;
    Ok(HufOutcome::Fresh {
        table: Box::new(table),
        stream_len: entropy.huf_stream_buf.len(),
        tree_header_len: entropy.huf_header_buf.len(),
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
    pub entropy: &'a mut EntropyScratch,
    pub sequences: &'a mut SequenceScratch,
}

fn raw_fallback_section(
    literals: &[u8],
    sequences: &[CompressSeq],
    ctx: &mut EncodeBodyCtx<'_>,
    out: &mut Vec<u8>,
) -> Result<EncodedLiteralSection, Error> {
    raw_literals_section(
        literals,
        sequences,
        ctx.params,
        out,
        ctx.prev_fse,
        &mut *ctx.entropy,
        &mut *ctx.sequences,
    )
}

fn c_lit_size_of(outcome: &HufOutcome) -> Result<u32, Error> {
    match outcome {
        HufOutcome::Raw => Ok(0),
        HufOutcome::Rle => Ok(1),
        HufOutcome::Repeat { stream_len, .. } => {
            u32::try_from(*stream_len).map_err(|_| Error::InvalidBlock)
        }
        HufOutcome::Fresh {
            stream_len,
            tree_header_len,
            ..
        } => u32::try_from(*tree_header_len + *stream_len).map_err(|_| Error::InvalidBlock),
    }
}

/// Single-symbol literals: RLE section (C `ZSTD_compressRleLiteralsBlock`).
fn single_symbol_rle_section(
    literals: &[u8],
    sequences: &[CompressSeq],
    c_lit_size: u32,
    src_size: usize,
    src_size_u32: u32,
    ctx: &mut EncodeBodyCtx<'_>,
    out: &mut Vec<u8>,
) -> Result<Option<EncodedLiteralSection>, Error> {
    if c_lit_size != 1 {
        return Ok(None);
    }
    let all_identical = literals.iter().all(|&b| b == literals[0]);
    if src_size >= 8 || all_identical {
        return encode_rle_literals_section(RleLiteralSectionInput {
            out,
            literals,
            sequences,
            params: ctx.params,
            src_size_u32,
            prev_fse: ctx.prev_fse,
            entropy: &mut *ctx.entropy,
            seq_scratch: &mut *ctx.sequences,
        })
        .map(Some);
    }
    Ok(None)
}

/// Writes the literals header + stream for a Repeat/Fresh outcome; returns the
/// fresh table carried forward when the table was rebuilt.
fn emit_stream_section(
    outcome: HufOutcome,
    ctx: &EncodeBodyCtx<'_>,
    out: &mut Vec<u8>,
    src_size_u32: u32,
) -> Result<Option<HuffmanTable>, Error> {
    let mut fresh_table = None;
    match outcome {
        HufOutcome::Raw => {
            unreachable!("minGain already rejects a raw literals section (cLitSize == 0)")
        }
        HufOutcome::Rle => unreachable!("single-symbol literals already emitted the RLE section"),
        HufOutcome::Repeat {
            stream_len,
            single_stream,
        } => {
            let lit_header = literals_header_bytes(
                src_size_u32,
                u32::try_from(stream_len).map_err(|_| Error::InvalidBlock)?,
                single_stream,
                3,
            )?;
            out.extend_from_slice(&lit_header);
            out.extend_from_slice(&ctx.entropy.huf_stream_buf[..stream_len]);
        }
        HufOutcome::Fresh {
            table,
            stream_len,
            tree_header_len,
            single_stream,
        } => {
            let lit_header = literals_header_bytes(
                src_size_u32,
                u32::try_from(tree_header_len + stream_len).map_err(|_| Error::InvalidBlock)?,
                single_stream,
                2,
            )?;
            out.extend_from_slice(&lit_header);
            out.extend_from_slice(&ctx.entropy.huf_header_buf[..tree_header_len]);
            out.extend_from_slice(&ctx.entropy.huf_stream_buf[..stream_len]);
            fresh_table = Some(*table);
        }
    }
    Ok(fresh_table)
}

pub(crate) fn encode_compressed_body(
    data: &[u8],
    literals: &[u8],
    sequences: &[CompressSeq],
    out: &mut Vec<u8>,
    mut ctx: EncodeBodyCtx<'_>,
) -> Result<EncodedLiteralSection, Error> {
    let ctx = &mut ctx;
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
        return raw_fallback_section(literals, sequences, ctx, out);
    }

    let outcome = huf_compress(
        literals,
        sequences,
        ctx.params,
        ctx.prev_huf,
        &mut *ctx.entropy,
    )?;
    let c_lit_size = c_lit_size_of(&outcome)?;

    // minGain check (C `ZSTD_compressLiterals`): emit raw when the section
    // does not beat the raw literals section.
    let min_gain_c = min_gain(src_size, ctx.params.strategy);
    if c_lit_size == 0 || c_lit_size as usize >= src_size.saturating_sub(min_gain_c) {
        return raw_fallback_section(literals, sequences, ctx, out);
    }

    // Single-symbol literals: RLE section (C `ZSTD_compressRleLiteralsBlock`).
    if let Some(section) = single_symbol_rle_section(
        literals,
        sequences,
        c_lit_size,
        src_size,
        src_size_u32,
        ctx,
        out,
    )? {
        return Ok(section);
    }

    let start = out.len();
    let fresh_table = emit_stream_section(outcome, ctx, out, src_size_u32)?;
    let next_fse = encode_sequences_tail(
        sequences,
        ctx.params,
        out,
        ctx.prev_fse,
        &mut *ctx.entropy,
        &mut *ctx.sequences,
    )?;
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

/// Inputs for one block's encoding pass: frame window, block range and the
/// per-call scratch/state shared with the plain path.
pub(crate) struct EncodeBlockCtx<'a> {
    pub(crate) frame: &'a [u8],
    pub(crate) range: std::ops::Range<usize>,
    pub(crate) last_block: bool,
    pub(crate) first_block: bool,
    pub(crate) params: CParams,
    pub(crate) shared: &'a mut FrameShared,
    pub(crate) workspace: &'a mut CompressWorkspace,
    pub(crate) max_block_size: usize,
    pub(crate) external_seqs: Option<&'a mut RawSeqStore>,
}

/// Encodes one block: raw/RLE/compressed selection. `first_block` mirrors the
/// C reference, which suppresses RLE emission for the first frame block.
fn early_raw_block(shared: &mut FrameShared, data: &[u8], last_block: bool) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() < MIN_PRESKIP_SIZE {
        demote_offcode_repeat_mode(&mut shared.fse);
        return Some(encode_raw_block(data, last_block));
    }
    None
}

fn split_path(
    input: &super::split::SplitBlockInput,
    shared: &mut FrameShared,
    workspace: &mut CompressWorkspace,
    max_block_size: usize,
) -> Result<Vec<u8>, Error> {
    super::split::encode_split_block(
        input,
        shared,
        &mut workspace.block,
        max_block_size,
        &mut workspace.entropy,
        &mut workspace.sequences,
    )
}

pub(crate) fn encode_block(ctx: EncodeBlockCtx<'_>) -> Result<Vec<u8>, Error> {
    let EncodeBlockCtx {
        frame,
        range,
        last_block,
        first_block,
        params,
        shared,
        workspace,
        max_block_size,
        external_seqs,
    } = ctx;
    let data = &frame[range.clone()];
    // C-faithful pre-skip: below the minimum block size, never attempt compression.
    if let Some(raw) = early_raw_block(shared, data, last_block) {
        return Ok(raw);
    }
    workspace.block.block_body.clear();
    let saved_row_rep = shared.row_rep;
    let saved_next_to_update = shared.row_next_to_update;
    build_sequences(BlockPipelineCtx {
        frame,
        block_start: range.start,
        block_end: range.end,
        params,
        shared,
        workspace,
        max_block_size,
        external_seqs,
    })?;

    if super::split::splitter_enabled(&params) && shared.matcher.seqs.len() > 4 {
        // C seeds the split loop's dRep/cRep from prevCBlock->rep (the pre-match
        // persistent rep), not from the post-matcher write-back. Restore it here.
        shared.row_rep = saved_row_rep;
        let input = super::split::SplitBlockInput {
            frame,
            block_start: range.start,
            block_end: range.end,
            last_block,
            first_block,
            params,
        };
        let result = split_path(&input, shared, workspace, max_block_size);
        if result.is_err() {
            restore_row_state(shared, saved_row_rep, saved_next_to_update);
        }
        return result;
    }
    let ctx = EncodeBodyCtx {
        params,
        prev_huf: shared.prev_huf.as_ref(),
        prev_fse: &shared.fse,
        max_block_size,
        entropy: &mut workspace.entropy,
        sequences: &mut workspace.sequences,
    };
    let section = encode_compressed_body(
        data,
        &shared.matcher.literals_buf,
        &shared.matcher.seqs,
        &mut workspace.block.block_body,
        ctx,
    )?;
    finish_compressed(FinishCtx {
        shared,
        workspace,
        params,
        data,
        section,
        first_block,
        last_block,
        saved_row_rep,
        saved_next_to_update,
    })
}

/// Everything `finish_compressed` needs beyond the encoded body section.
struct FinishCtx<'a> {
    shared: &'a mut FrameShared,
    workspace: &'a CompressWorkspace,
    params: CParams,
    data: &'a [u8],
    section: EncodedLiteralSection,
    first_block: bool,
    last_block: bool,
    saved_row_rep: [u32; 3],
    saved_next_to_update: usize,
}

/// RLE suppression + raw fallback + final compressed emission after the body
/// is encoded. `shared` is updated only on the compressed path.
fn finish_compressed(ctx: FinishCtx<'_>) -> Result<Vec<u8>, Error> {
    let FinishCtx {
        shared,
        workspace,
        params,
        data,
        section,
        first_block,
        last_block,
        saved_row_rep,
        saved_next_to_update,
    } = ctx;
    let c_size = section.size;
    let all_identical = data.iter().all(|&b| b == data[0]);
    // RLE suppression (C reference: `cSize < rleMaxLength && ZSTD_isRLE(ip, srcSize)`
    // and not the first block).
    if !first_block && c_size < RLE_MAX_LENGTH && all_identical {
        restore_row_state(shared, saved_row_rep, saved_next_to_update);
        return Ok(encode_rle_block(
            data[0],
            u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?,
            last_block,
        ));
    }
    // Savings accounting (C reference: `ZSTD_minGain`).
    let max_c_size = data.len() - min_gain(data.len(), params.strategy);
    if c_size >= max_c_size {
        return Ok(raw_fallback(
            shared,
            saved_row_rep,
            saved_next_to_update,
            data,
            last_block,
        ));
    }
    if workspace.block.block_body.len() < data.len() {
        // C reference: the compressed block header stores the compressed
        // body size, not the regenerated size.
        // C `confirmRepcodesAndEntropyTables`: nextCBlock becomes prevCBlock.
        if let Some(table) = section.fresh_table {
            shared.prev_huf = Some(PrevHufTable {
                table,
                repeat_mode: RepeatMode::Check,
            });
        }
        if let Some(next) = section.next_fse {
            shared.fse = next;
            demote_offcode_repeat_mode(&mut shared.fse);
        }
        let mut out = block_header_bytes(last_block, 2, u32::try_from(c_size).unwrap_or(0));
        out.extend_from_slice(&workspace.block.block_body);
        Ok(out)
    } else {
        Ok(raw_fallback(
            shared,
            saved_row_rep,
            saved_next_to_update,
            data,
            last_block,
        ))
    }
}

#[cfg(test)]
mod tests;
