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

pub(crate) mod dispatch;
pub(crate) mod fill;

#[cfg(test)]
mod tests;

use crate::common::{RepStartType, offset_to_offbase};
use crate::compress::block::{DictMode, FrameShared};
use crate::compress::ldm::generate::{RawSeq, RawSeqStore};
use crate::compress::params::CParams;
use crate::compress::params::resolve_row_match_finder;
use crate::compress::sequences::CompressSeq;
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::CompressWorkspace;
use fill::{HASH_READ_SIZE, dfast_fill_tables, fill_tables_and_compress_segment};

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
    )?;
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
    // With a CDict path (attach/copy), C overrides `useRowMatchFinder`
    // with the CDict's decision, as on the plain path.
    let row_enabled = if shared.dict_params.is_some() || shared.dict_mode == DictMode::Copy {
        shared.dict_flags.dict_row_matchfinder
    } else {
        resolve_row_match_finder(None, strategy, u32::from(params.window_log.get()))
    };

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

/// Per-segment plumbing for the non-opt LDM block compressor.
pub(crate) struct SegmentCtx<'a> {
    pub(crate) strategy: Strategy,
    pub(crate) frame: &'a [u8],
    pub(crate) seg_start: usize,
    pub(crate) seg_end: usize,
    pub(crate) params: &'a CParams,
    pub(crate) shared: &'a mut FrameShared,
    pub(crate) workspace: &'a mut CompressWorkspace,
    pub(crate) max_block_size: usize,
    pub(crate) rep: &'a mut RepStartType,
    pub(crate) next_to_update: &'a mut usize,
    pub(crate) hash_salt: &'a mut u64,
    pub(crate) hash_salt_entropy: &'a mut u32,
    pub(crate) prefix_len: usize,
    pub(crate) row_enabled: bool,
    /// Per-block, not per-segment: C `isFirstBlock` is cleared after a whole
    /// block (`ZSTD_compressBlock_internal` / `ZSTD_compressSeqStore_singleBlock`
    /// apply it to the block's `src`/`srcSize`), while LDM segments are only
    /// `blockCompressor` calls inside `ZSTD_ldm_blockCompress`. Deriving it
    /// from `seg_start == prefix_len` would mark later segments of the first
    /// block as non-first.
    pub(crate) first_block: bool,
}
