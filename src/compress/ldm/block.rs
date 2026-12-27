//! Port of the C `ZSTD_ldm_blockCompress` non-opt path — the MT per-job
//! external-sequence-store consumption.
//!
//! Fast and `DFast` (absolute-position strategies that carry rep/table state
//! across blocks), the column-based Greedy/Lazy/Lazy2/BtLazy2 matchfinders
//! (6.8.8.2–6.8.8.5), and the row-based Greedy/Lazy/Lazy2 matchfinders
//! (6.8.8.7d/8d) are dispatched into this wrapper.
//!
//! The wrapper owns the rep history and the table-update position across
//! blocks of a job:
//! - The wrapper-owned `rep[]` is handed to the strategies indirectly
//!   (`FastState.rep_offset` / `DoubleFastShared.offset`) before each segment call;
//!   the strategies write the post-call rep history back into those slots,
//!   which the wrapper then rotates after each segment (as C does).
//! - The C tables are filled once per segment boundary via
//!   `fill_fast_tables` (Fast/DFast only); the other strategies fill internally.
//!
//! Known approximations: the LDM wrapper stores each external sequence's
//! literal run and match verbatim (offsets and lengths are not re-derived
//! from the block-compressor output), exactly as C does.

use crate::common::{RepStartType, offset_to_offbase};
use crate::compress::block::FrameShared;
use crate::compress::hash_table::hash_ptr;
use crate::compress::ldm::generate::{RawSeq, RawSeqStore};
use crate::compress::params::CParams;
use crate::compress::params::MinMatch;
use crate::compress::params::resolve_row_match_finder;
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::btlazy2::btlazy2_sequences;
use crate::compress::strategy::double_fast::double_fast_sequences;
use crate::compress::strategy::fast::fast_sequences;
use crate::compress::strategy::greedy::greedy_sequences;
use crate::compress::strategy::greedy_row::greedy_row_sequences;
use crate::compress::strategy::lazy::lazy_sequences;
use crate::compress::strategy::lazy_row::{lazy_row_sequences, lazy2_row_sequences};
use crate::compress::strategy::lazy2::lazy2_sequences;
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::CompressWorkspace;

const HASH_READ_SIZE: usize = 8;

/// C `ZSTD_ldm_skipSequences`: consume `src_size` bytes of the external
/// sequence store in place.
fn ldm_skip_sequences(
    store: &mut RawSeqStore,
    src_size: usize,
    min_match: u32,
) -> Result<(), Error> {
    let mut src_size = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
    while src_size > 0 && store.pos < store.seq.len() {
        let current = store.seq[store.pos];
        if src_size <= current.lit_length {
            // Skip past srcSize literals.
            store.seq[store.pos].lit_length -= src_size;
            return Ok(());
        }
        src_size -= current.lit_length;
        store.seq[store.pos].lit_length = 0;
        if src_size < current.match_length {
            // Skip past the first srcSize of the match.
            let new_match = current.match_length - src_size;
            store.seq[store.pos].match_length = new_match;
            if new_match < min_match {
                // The match is too short: omit it and merge its leftover into
                // the next sequence's literal run.
                if store.pos + 1 < store.seq.len() {
                    let next = &mut store.seq[store.pos + 1];
                    next.lit_length += new_match;
                }
                store.pos += 1;
            }
            return Ok(());
        }
        src_size -= current.match_length;
        store.seq[store.pos].match_length = 0;
        store.pos += 1;
    }
    Ok(())
}

/// C `maybeSplitSequence`: returns the sequence to handle; the store is advanced
/// in place (see `ldm_skip_sequences`). Positions are kept in u32 because the
/// C store fields are all u32.
fn maybe_split_sequence(
    store: &mut RawSeqStore,
    remaining: usize,
    min_match: u32,
) -> Result<RawSeq, Error> {
    if store.pos >= store.seq.len() {
        return Err(Error::InvalidBlock);
    }
    let remaining = u32::try_from(remaining).map_err(|_| Error::InvalidBlock)?;
    let mut sequence = store.seq[store.pos];
    if sequence.offset == 0 {
        return Err(Error::InvalidBlock);
    }
    // Likely: no partial sequence.
    if remaining >= sequence.lit_length + sequence.match_length {
        store.pos += 1;
        return Ok(sequence);
    }
    // Cut the sequence short (offset == 0 => the rest is literals).
    if remaining <= sequence.lit_length {
        sequence.offset = 0;
    } else {
        sequence.match_length = remaining - sequence.lit_length;
        if sequence.match_length < min_match {
            sequence.offset = 0;
        }
    }
    // Skip past `remaining` bytes in the store.
    ldm_skip_sequences(store, remaining as usize, min_match)?;
    Ok(sequence)
}

/// C `ZSTD_ldm_limitTableUpdate`: shrink `nextToUpdate` toward the anchor when
/// it is far away.
fn limit_table_update(next_to_update: &mut usize, anchor: usize) {
    let curr = anchor;
    if curr > *next_to_update + 1024 {
        *next_to_update = curr - usize::min(512, curr - *next_to_update - 1024);
    }
}

/// `DFast` double-hash fill: insert [`ip_start`, `ip_end`) — `ip_start..ip_end` inclusive step 3.
/// `long_table`/`small_table` are resized if fresh.
fn dfast_fill_tables(
    frame: &[u8],
    ip_start: usize,
    ip_end: usize,
    params: &CParams,
    long_table: &mut Vec<u32>,
    small_table: &mut Vec<u32>,
) -> Result<(), Error> {
    let hlog_long = params.hash_log.get();
    let hlog_small = params.chain_log.get();
    if long_table.is_empty() {
        long_table.resize(1usize << hlog_long, 0);
    }
    if small_table.is_empty() {
        small_table.resize(1usize << hlog_small, 0);
    }
    let mut ip = ip_start;
    while ip + 2 <= ip_end {
        let curr = ip;
        let lg = hash_ptr(&frame[ip..], hlog_long, MinMatch::MinMatch8);
        let ls = hash_ptr(&frame[ip..], hlog_small, params.min_match);
        long_table[lg as usize] = u32::try_from(curr).map_err(|_| Error::InvalidBlock)?;
        small_table[ls as usize] = u32::try_from(curr).map_err(|_| Error::InvalidBlock)?;
        ip += 3;
    }
    Ok(())
}

/// History tables filled by the Fast/DFast pre-pass (`ZSTD_ldm_fillFastTables`).
struct FillTablesTables<'a> {
    long: &'a mut Vec<u32>,
    small: &'a mut Vec<u32>,
    fast: &'a mut Vec<u32>,
}

// C `ZSTD_ldm_fillFastTables` (Fast/DFast only; other strategies fill
// internally). Fills the history tables from `next_to_update` to `end -
// HASH_READ_SIZE`. Positions are absolute (frame-relative).
fn fill_fast_tables(
    strategy: Strategy,
    frame: &[u8],
    next_to_update: usize,
    end: usize,
    params: &CParams,
    tables: FillTablesTables<'_>,
) -> Result<(), Error> {
    let FillTablesTables { long, small, fast } = tables;
    let iend = end.saturating_sub(HASH_READ_SIZE);
    match strategy {
        Strategy::Fast => {
            let hlog = params.hash_log.get();
            if fast.is_empty() {
                fast.resize(1usize << hlog, 0);
            }
            let mut ip = next_to_update;
            while ip + 3 < iend + 2 {
                let h = hash_ptr(&frame[ip..], hlog, params.min_match);
                fast[h as usize] = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
                ip += 3;
            }
        }
        Strategy::DFast => {
            dfast_fill_tables(frame, next_to_update, iend, params, long, small)?;
        }
        _ => {}
    }
    Ok(())
}

/// Inputs for one block's non-opt LDM compression: the frame window, the
/// block range, per-job shared state and the external sequence store.
pub(crate) struct LdmBlockCtx<'a> {
    pub(crate) frame: &'a [u8],
    pub(crate) block_start: usize,
    pub(crate) block_end: usize,
    pub(crate) params: &'a CParams,
    pub(crate) shared: &'a mut FrameShared,
    pub(crate) workspace: &'a mut CompressWorkspace,
    pub(crate) max_block_size: usize,
    pub(crate) external_seqs: &'a mut RawSeqStore,
}

/// Generates the LDM sequence store for one single-thread block, mirroring
/// C `ZSTD_ldm_generateSequences` called from `ZSTD_buildSeqStore` (the
/// `LdState` persists across blocks of the job, like the MT serial state).
/// The dictionary is not loaded into the LDM hash table: for large inputs
/// C takes the byCopyingCDict path (`ZSTD_resetCCtx_byCopyingCDict`), which
/// copies the matchfinder tables but not the LDM dict table, so LDM matches
/// only point within the input.
pub(crate) fn ldm_store_for_block(
    shared: &mut FrameShared,
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    params: &CParams,
) -> Result<RawSeqStore, Error> {
    let ldm_params = crate::compress::ldm::LdmParams::with_overrides(params, &shared.ldm_overrides);
    let src_size = block_end - block_start;
    let mut store = RawSeqStore::new((src_size / ldm_params.min_match_length as usize).max(1));
    let state = shared
        .ldm_state
        .get_or_insert_with(|| crate::compress::ldm::LdState::new(-2, &ldm_params));
    crate::compress::ldm::window_update(
        state,
        i64::try_from(block_start).map_err(|_| Error::InvalidBlock)?,
        src_size,
        false,
        true,
    );
    crate::compress::ldm::generate_sequences(
        state,
        &mut store,
        &ldm_params,
        frame,
        block_start,
        block_end,
    )?;
    Ok(store)
}

/// Runs the non-opt LDM path for the block `frame[block_start..block_end]`.
/// Literal/sequence outputs are appended to `shared.matcher.literals_buf` /
/// `shared.matcher.seqs` (accumulated across the whole block, like the plain
/// path); the wrapper-owned `shared.ldm_rep` / `shared.ldm_next_to_update`
/// persist across blocks of the job.
pub(crate) fn ldm_block_compress(ctx: LdmBlockCtx<'_>) -> Result<(), Error> {
    let LdmBlockCtx {
        frame,
        block_start,
        block_end,
        params,
        shared,
        workspace,
        max_block_size,
        external_seqs,
    } = ctx;
    let strategy = params.strategy;
    let iend = block_end;
    let min_match = params.min_match as u32;
    let prefix_len = shared.prefix_len;
    // Per-block: the frame loop starts the first block of a job at `prefix_len`.
    // Every LDM segment of this block shares this value.
    let first_block = block_start == prefix_len;
    // Row matchfinder resolution (auto mode). Currently unsupported in the
    // Rust port: call_block_compressor falls back to the column path with an
    // explicit TODO (see below). btlazy2 is column-only in C and in Rust.
    let row_enabled = resolve_row_match_finder(None, strategy, u32::from(params.window_log.get()));

    let mut next_to_update = shared.ldm_next_to_update;
    let mut rep = shared.ldm_rep;
    // Row salt/entropy are job-level state, like `rep`/`next_to_update`:
    // carried across this block's segments and written back below.
    let mut hash_salt = shared.row_hash_salt;
    let mut hash_salt_entropy = shared.row_hash_salt_entropy;

    // DFast's `init_job_state` seeds tables for the prefix on the first call
    // but also resets `offset` to zero. Pre-seed the tables here (replicating
    // C `ZSTD_fillDoubleHashTableForCCtx`'s prefix loop) and mark the job
    // initialized so the strategy's init returns early without clobbering
    // the wrapper-owned rep history.
    if strategy == Strategy::DFast && !shared.dfast.initialized && prefix_len > 0 {
        let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        dfast_fill_tables(
            frame,
            0,
            fi_end,
            params,
            &mut shared.matcher.hash_long,
            &mut shared.matcher.hash_small,
        )?;
        shared.dfast.initialized = true;
    }

    let mut ip = block_start;

    // Loop through each external sequence and compress the literal segment.
    while external_seqs.pos < external_seqs.seq.len() && ip < iend {
        let remaining = iend - ip;
        let sequence = maybe_split_sequence(external_seqs, remaining, min_match)?;
        // End signal: remaining content is literals.
        if sequence.offset == 0 {
            break;
        }
        if ip + sequence.lit_length as usize + sequence.match_length as usize > iend {
            return Err(Error::InvalidBlock);
        }
        let (appended, internal_literal_sum) = fill_tables_and_compress_segment(&mut SegmentCtx {
            strategy,
            frame,
            seg_start: ip,
            seg_end: ip + sequence.lit_length as usize,
            params,
            shared,
            workspace,
            max_block_size,
            rep: &mut rep,
            next_to_update: &mut next_to_update,
            hash_salt: &mut hash_salt,
            hash_salt_entropy: &mut hash_salt_entropy,
            prefix_len,
            row_enabled,
            first_block,
        })?;
        ip += sequence.lit_length as usize;

        // Rotate the wrapper rep (now holding the strategy write-back).
        rep[2] = rep[1];
        rep[1] = rep[0];
        rep[0] = sequence.offset;

        // Store the sequence: the trailing literal run of the segment, plus
        // the LDM match (wrapped as btopt-style offBase).
        let trailing = appended - internal_literal_sum;
        shared.matcher.seqs.push(CompressSeq {
            literals_length: u32::try_from(trailing).map_err(|_| Error::InvalidBlock)?,
            off_base: offset_to_offbase(sequence.offset),
            match_length: sequence.match_length,
        });

        ip += sequence.match_length as usize;
    }

    // Fill the tables for the block compressor and compress the last literals.
    fill_tables_and_compress_segment(&mut SegmentCtx {
        strategy,
        frame,
        seg_start: ip,
        seg_end: iend,
        params,
        shared,
        workspace,
        max_block_size,
        rep: &mut rep,
        next_to_update: &mut next_to_update,
        hash_salt: &mut hash_salt,
        hash_salt_entropy: &mut hash_salt_entropy,
        prefix_len,
        row_enabled,
        first_block,
    })?;

    shared.ldm_next_to_update = next_to_update;
    shared.ldm_rep = rep;
    shared.row_hash_salt = hash_salt;
    shared.row_hash_salt_entropy = hash_salt_entropy;
    Ok(())
}

/// Pre-fills the history tables for `[next_to_update, seg_start)` and runs the
/// strategy's block compressor over the segment `[seg_start, seg_end)`.
fn fill_tables_and_compress_segment(ctx: &mut SegmentCtx<'_>) -> Result<(usize, usize), Error> {
    limit_table_update(ctx.next_to_update, ctx.seg_start);
    fill_fast_tables(
        ctx.strategy,
        ctx.frame,
        *ctx.next_to_update,
        ctx.seg_start,
        ctx.params,
        FillTablesTables {
            long: &mut ctx.shared.matcher.hash_long,
            small: &mut ctx.shared.matcher.hash_small,
            fast: &mut ctx.shared.matcher.hash_fast,
        },
    )?;
    call_block_compressor(ctx)
}

/// Per-segment plumbing for the non-opt LDM block compressor.
struct SegmentCtx<'a> {
    strategy: Strategy,
    frame: &'a [u8],
    seg_start: usize,
    seg_end: usize,
    params: &'a CParams,
    shared: &'a mut FrameShared,
    workspace: &'a mut CompressWorkspace,
    max_block_size: usize,
    rep: &'a mut RepStartType,
    next_to_update: &'a mut usize,
    hash_salt: &'a mut u64,
    hash_salt_entropy: &'a mut u32,
    prefix_len: usize,
    row_enabled: bool,
    /// Per-block, not per-segment: C `isFirstBlock` is cleared after a whole
    /// block (`ZSTD_compressBlock_internal` / `ZSTD_compressSeqStore_singleBlock`
    /// apply it to the block's `src`/`srcSize`), while LDM segments are only
    /// `blockCompressor` calls inside `ZSTD_ldm_blockCompress`. Deriving it
    /// from `seg_start == prefix_len` would mark later segments of the first
    /// block as non-first.
    first_block: bool,
}

/// Runs the strategy for one segment. Returns `(bytes_appended,
/// internal_literal_sum)`: the total literal bytes the segment call added to
/// `shared.matcher.literals_buf` and the sum of the internal sequences'
/// `literals_length` (the difference is the trailing literal run).
///
/// Fast/DFast/greedy/lazy/lazy2/btlazy2 strategies write directly into
/// `shared.matcher.literals_buf` / `shared.matcher.seqs`. `DFast` clears the
/// output buffers at the start of the call, so it is handed per-segment temp
/// buffers and the results are appended by the wrapper afterwards.
fn fast_arm(ctx: &mut SegmentCtx<'_>) -> Result<(), Error> {
    let SegmentCtx {
        frame,
        seg_start,
        seg_end,
        prefix_len,
        params,
        shared,
        rep,
        ..
    } = ctx;
    let frame = *frame;
    let seg_start = *seg_start;
    let seg_end = *seg_end;
    let prefix_len = *prefix_len;
    let params = *params;
    shared.fast.rep_offset = [rep[0], rep[1]];
    fast_sequences(
        crate::compress::strategy::fast::FastSegmentInput {
            frame,
            block_start: seg_start,
            block_end: seg_end,
            prefix_len,
            params,
            table: &mut shared.matcher.hash_fast,
            state: &mut shared.fast,
            dict_prefix: shared.dict_prefix,
        },
        &mut shared.matcher.literals_buf,
        &mut shared.matcher.seqs,
    )?;
    rep[0] = shared.fast.rep_offset[0];
    rep[1] = shared.fast.rep_offset[1];
    Ok(())
}

fn dfast_arm(ctx: &mut SegmentCtx<'_>) -> Result<(usize, usize), Error> {
    let SegmentCtx {
        frame,
        seg_start,
        seg_end,
        prefix_len,
        params,
        shared,
        workspace,
        max_block_size,
        rep,
        first_block,
        ..
    } = ctx;
    let frame = *frame;
    let params = *params;
    let seg_start = *seg_start;
    let seg_end = *seg_end;
    let prefix_len = *prefix_len;
    let max_block_size = *max_block_size;
    shared.dfast.offset = [rep[0], rep[1], rep[2]];
    let mut temp_literals = Vec::new();
    let mut temp_seqs = Vec::new();
    double_fast_sequences(
        crate::compress::strategy::double_fast::DoubleFastSegmentInput {
            data: frame,
            block_start: seg_start,
            block_end: seg_end,
            prefix_len,
            params,
            long_table: &mut shared.matcher.hash_long,
            small_table: &mut shared.matcher.hash_small,
            shared: &mut shared.dfast,
            max_block_size,
            entropy: &mut workspace.entropy,
            seq_scratch: &mut workspace.sequences,
            probe_body: &mut workspace.block.probe_body,
            prev_huf: shared.prev_huf.as_ref(),
            prev_fse: &shared.fse,
            first_block: *first_block,
            dict_prefix: shared.dict_prefix,
            attach: false,
            dict_params: None,
            dict_long_table: &mut shared.matcher.dict_long,
            dict_small_table: &mut shared.matcher.dict_small,
        },
        &mut temp_literals,
        &mut temp_seqs,
    )?;
    let internal_literal_sum: usize = temp_seqs.iter().map(|s| s.literals_length as usize).sum();
    shared
        .matcher
        .literals_buf
        .extend_from_slice(&temp_literals);
    rep[0] = shared.dfast.offset[0];
    rep[1] = shared.dfast.offset[1];
    shared.matcher.seqs.extend(temp_seqs);
    Ok((temp_literals.len(), internal_literal_sum))
}

fn row_arm(ctx: &mut SegmentCtx<'_>) -> Result<(), Error> {
    let SegmentCtx {
        strategy,
        frame,
        seg_start,
        seg_end,
        prefix_len,
        params,
        shared,
        rep,
        next_to_update,
        hash_salt,
        hash_salt_entropy,
        ..
    } = ctx;
    let frame = *frame;
    let params = *params;
    let seg_start = *seg_start;
    let seg_end = *seg_end;
    let prefix_len = *prefix_len;
    match strategy {
        Strategy::Greedy => greedy_row_sequences(
            crate::compress::strategy::row::RowSegmentInput {
                frame,
                start: seg_start,
                end: seg_end,
                prefix_len,
                rep,
                next_to_update,
                params,
                hash_table: &mut shared.matcher.hash_table,
                tag_table: &mut shared.matcher.tag_table,
                hash_cache: &mut shared.matcher.hash_cache,
                hash_salt,
                hash_salt_entropy,
            },
            &mut shared.matcher.literals_buf,
            &mut shared.matcher.seqs,
        )?,
        Strategy::Lazy => lazy_row_sequences(
            crate::compress::strategy::row::RowSegmentInput {
                frame,
                start: seg_start,
                end: seg_end,
                prefix_len,
                rep,
                next_to_update,
                params,
                hash_table: &mut shared.matcher.hash_table,
                tag_table: &mut shared.matcher.tag_table,
                hash_cache: &mut shared.matcher.hash_cache,
                hash_salt,
                hash_salt_entropy,
            },
            &mut shared.matcher.literals_buf,
            &mut shared.matcher.seqs,
        )?,
        Strategy::Lazy2 => lazy2_row_sequences(
            crate::compress::strategy::row::RowSegmentInput {
                frame,
                start: seg_start,
                end: seg_end,
                prefix_len,
                rep,
                next_to_update,
                params,
                hash_table: &mut shared.matcher.hash_table,
                tag_table: &mut shared.matcher.tag_table,
                hash_cache: &mut shared.matcher.hash_cache,
                hash_salt,
                hash_salt_entropy,
            },
            &mut shared.matcher.literals_buf,
            &mut shared.matcher.seqs,
        )?,
        _ => unreachable!("btlazy2 is column-only (row matchfinder not supported)"),
    }
    Ok(())
}

fn column_arm(ctx: &mut SegmentCtx<'_>) -> Result<(), Error> {
    let SegmentCtx {
        strategy,
        frame,
        seg_start,
        seg_end,
        prefix_len,
        params,
        shared,
        rep,
        next_to_update,
        ..
    } = ctx;
    let frame = *frame;
    let params = *params;
    let seg_start = *seg_start;
    let seg_end = *seg_end;
    let prefix_len = *prefix_len;
    let hash_table = &mut shared.matcher.hash_table;
    let chain_table = &mut shared.matcher.chain_table;
    match strategy {
        Strategy::Greedy => greedy_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame,
                start: seg_start,
                end: seg_end,
                prefix_len,
                rep,
                next_to_update,
                params,
                hash_table,
                chain_table,
            },
            &mut shared.matcher.literals_buf,
            &mut shared.matcher.seqs,
        )?,
        Strategy::Lazy => lazy_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame,
                start: seg_start,
                end: seg_end,
                prefix_len,
                rep,
                next_to_update,
                params,
                hash_table,
                chain_table,
            },
            &mut shared.matcher.literals_buf,
            &mut shared.matcher.seqs,
        )?,
        Strategy::Lazy2 => lazy2_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame,
                start: seg_start,
                end: seg_end,
                prefix_len,
                rep,
                next_to_update,
                params,
                hash_table,
                chain_table,
            },
            &mut shared.matcher.literals_buf,
            &mut shared.matcher.seqs,
        )?,
        _ => btlazy2_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame,
                start: seg_start,
                end: seg_end,
                prefix_len,
                rep,
                next_to_update,
                params,
                hash_table,
                chain_table,
            },
            &mut shared.matcher.literals_buf,
            &mut shared.matcher.seqs,
        )?,
    }
    Ok(())
}

/// Runs the strategy for one segment. Returns `(bytes_appended,
/// internal_literal_sum)`: the total literal bytes the segment call added to
/// `shared.matcher.literals_buf` and the sum of the internal sequences'
/// `literals_length` (the difference is the trailing literal run).
///
/// Fast/DFast/greedy/lazy/lazy2/btlazy2 strategies write directly into
/// `shared.matcher.literals_buf` / `shared.matcher.seqs`. `DFast` clears the
/// output buffers at the start of the call, so it is handed per-segment temp
/// buffers and the results are appended by the wrapper afterwards.
fn call_block_compressor(ctx: &mut SegmentCtx<'_>) -> Result<(usize, usize), Error> {
    let strategy = ctx.strategy;
    let seg_start = ctx.seg_start;
    let seg_end = ctx.seg_end;
    let row_enabled = ctx.row_enabled;
    if seg_start >= seg_end {
        return Ok((0, 0));
    }
    let literals_before = ctx.shared.matcher.literals_buf.len();
    let seqs_before = ctx.shared.matcher.seqs.len();
    match strategy {
        Strategy::Fast => fast_arm(ctx)?,
        Strategy::DFast => return dfast_arm(ctx),
        Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2 | Strategy::BtLazy2 => {
            if row_enabled
                && matches!(
                    strategy,
                    Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2
                )
            {
                // Row-based matchfinder (6.8.8.7d/8d): absolute positions,
                // persisted hash_table, wrapper-owned rep/next_to_update.
                row_arm(ctx)?;
            } else {
                column_arm(ctx)?;
            }
        }
        _ => return Err(Error::InvalidBlock),
    }
    let appended = ctx.shared.matcher.literals_buf.len() - literals_before;
    let internal_literal_sum: usize = ctx
        .shared
        .matcher
        .seqs
        .iter()
        .skip(seqs_before)
        .map(|s| s.literals_length as usize)
        .sum();
    Ok((appended, internal_literal_sum))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::REP_START;
    use crate::compress::block::{BlockPipelineCtx, build_sequences};
    use crate::compress::ldm::generate::RawSeq;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::workspace::CompressWorkspace;

    /// TDD: the MT+LDM wrapper (external-sequence store) must be dispatched for
    /// column-based strategies (Greedy/Lazy/Lazy2/BtLazy2), not only Fast/DFast.
    /// Before the fix, `build_sequences` ignores the external store for Greedy and
    /// falls through to the plain greedy path (store.pos stays 0).
    #[test]
    fn build_sequences_dispatches_greedy_with_external_seqs() {
        let frame: Vec<u8> = (0..4096usize)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);

        // Fabricated external store: one literal/match pair covering bytes 0..40.
        let mut store = RawSeqStore::default();
        store.seq.push(RawSeq {
            offset: 1000,
            lit_length: 8,
            match_length: 32,
        });
        store.capacity = 1;

        let mut shared = FrameShared {
            ldm_rep: REP_START,
            ..FrameShared::default()
        };

        let mut workspace = CompressWorkspace::new();
        build_sequences(BlockPipelineCtx {
            frame: &frame,
            block_start: 0,
            block_end: frame.len(),
            params,
            shared: &mut shared,
            workspace: &mut workspace,
            max_block_size: 1 << 17,
            external_seqs: Some(&mut store),
        })
        .expect("greedy + external seqs must succeed");

        assert!(
            store.pos > 0,
            "external sequence store must be consumed by the LDM wrapper"
        );
        assert!(
            !shared.matcher.seqs.is_empty(),
            "LDM wrapper must push the LDM match sequence"
        );
    }
}

#[cfg(test)]
mod row_dispatch_tests {
    use super::*;
    use crate::common::REP_START;
    use crate::compress::block::{BlockPipelineCtx, build_sequences};
    use crate::compress::ldm::generate::RawSeq;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::workspace::CompressWorkspace;

    // 6.8.8.7d: W17 auto-mode greedy in the LDM wrapper must dispatch the
    // row-based compressor and produce output covering the segment.
    #[test]
    fn ldm_w17_auto_dispatches_row_greedy_and_covers_segment() {
        let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);

        let mut store = RawSeqStore::default();
        store.seq.push(RawSeq {
            offset: 1000,
            lit_length: 8,
            match_length: 32,
        });
        store.capacity = 1;

        let mut shared = FrameShared {
            ldm_rep: REP_START,
            ..FrameShared::default()
        };

        let mut workspace = CompressWorkspace::new();
        build_sequences(BlockPipelineCtx {
            frame: &frame,
            block_start: 0,
            block_end: frame.len(),
            params,
            shared: &mut shared,
            workspace: &mut workspace,
            max_block_size: 1 << 17,
            external_seqs: Some(&mut store),
        })
        .expect("LDM W17 auto-mode greedy must succeed");

        assert!(store.pos > 0, "external sequence store must be consumed");
        let lit_bytes: usize = shared.matcher.literals_buf.len();
        let match_bytes: usize = shared
            .matcher
            .seqs
            .iter()
            .map(|s| s.match_length as usize)
            .sum();
        assert!(
            lit_bytes + match_bytes >= frame.len() - 8,
            "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
            len = frame.len()
        );
    }

    // 6.8.8.8d: W17 auto-mode Lazy and Lazy2 in the LDM wrapper must dispatch
    // the row-based compressors and produce output covering the segment.
    #[test]
    fn ldm_w17_auto_dispatches_row_lazy_and_covers_segment() {
        let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);

        let mut store = RawSeqStore::default();
        store.seq.push(RawSeq {
            offset: 1000,
            lit_length: 8,
            match_length: 32,
        });
        store.capacity = 1;

        let mut shared = FrameShared {
            ldm_rep: REP_START,
            ..FrameShared::default()
        };

        let mut workspace = CompressWorkspace::new();
        build_sequences(BlockPipelineCtx {
            frame: &frame,
            block_start: 0,
            block_end: frame.len(),
            params,
            shared: &mut shared,
            workspace: &mut workspace,
            max_block_size: 1 << 17,
            external_seqs: Some(&mut store),
        })
        .expect("LDM W17 auto-mode Lazy must succeed");

        assert!(store.pos > 0, "external sequence store must be consumed");
        let lit_bytes: usize = shared.matcher.literals_buf.len();
        let match_bytes: usize = shared
            .matcher
            .seqs
            .iter()
            .map(|s| s.match_length as usize)
            .sum();
        assert!(
            lit_bytes + match_bytes >= frame.len() - 8,
            "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
            len = frame.len()
        );
    }

    #[test]
    fn ldm_w17_auto_dispatches_row_lazy2_and_covers_segment() {
        let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy2);

        let mut store = RawSeqStore::default();
        store.seq.push(RawSeq {
            offset: 1000,
            lit_length: 8,
            match_length: 32,
        });
        store.capacity = 1;

        let mut shared = FrameShared {
            ldm_rep: REP_START,
            ..FrameShared::default()
        };

        let mut workspace = CompressWorkspace::new();
        build_sequences(BlockPipelineCtx {
            frame: &frame,
            block_start: 0,
            block_end: frame.len(),
            params,
            shared: &mut shared,
            workspace: &mut workspace,
            max_block_size: 1 << 17,
            external_seqs: Some(&mut store),
        })
        .expect("LDM W17 auto-mode Lazy2 must succeed");

        assert!(store.pos > 0, "external sequence store must be consumed");
        let lit_bytes: usize = shared.matcher.literals_buf.len();
        let match_bytes: usize = shared
            .matcher
            .seqs
            .iter()
            .map(|s| s.match_length as usize)
            .sum();
        assert!(
            lit_bytes + match_bytes >= frame.len() - 8,
            "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
            len = frame.len()
        );
    }
}
