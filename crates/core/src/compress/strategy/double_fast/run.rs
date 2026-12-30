use super::hash::{HASH_READ_SIZE, dict_long_lookup, dict_small_lookup, hash_long, hash_small};
use super::match_search::{DoubleFastState, MatchSearchCtx};
use super::{DoubleFastSegmentFlags, DoubleFastSegmentInput, DoubleFastShared};
use crate::common::{REP_START, REP_START_LEN, RepStartType};
use crate::compress::block::{
    EncodeBodyCtx, PrevHufTable, RLE_MAX_LENGTH, encode_compressed_body, min_gain,
};
use crate::compress::hash_table::{ensure_table_size, hash_ptr, hash_value_from_le};
use crate::compress::params::{CParams, MinMatch};
use crate::compress::sequences::{CompressSeq, FseEntropy, resolve_off_codes};
use crate::error::Error;
use crate::workspace::{EntropyScratch, SequenceScratch};

const K_STEP_INCR: u32 = 1 << 8; // 1 << kSearchStrength (kSearchStrength = 8)

/// C `_cleanup` rotation on offsets (saved offsets move forward).
pub(crate) const fn cleanup_offsets(state: &mut DoubleFastState<'_>) {
    state.offset_saved[1] = if state.offset_saved[0] != 0 && state.offset[0] != 0 {
        state.offset_saved[0]
    } else {
        state.offset_saved[1]
    };
}

/// Mutable access to the retained history fields of a `DoubleFastShared` —
/// disjoint from the hash tables held by the matcher state.
pub(crate) struct SharedUpdates<'a> {
    pub(crate) offset: &'a mut RepStartType,
    pub(crate) offset_saved: &'a mut [u32; 2],
}

/// Block-encoding context for finishing a block: the byte range/params plus
/// the mutable literal/sequence outputs.
pub(crate) struct BlockEncodingCtx<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) block_start: u32,
    pub(crate) block_end: u32,
    pub(crate) params: CParams,
    pub(crate) iend: u32,
    pub(crate) max_block_size: usize,
    pub(crate) literals: &'a mut Vec<u8>,
    pub(crate) sequences: &'a mut [CompressSeq],
    pub(crate) probe_body: &'a mut Vec<u8>,
    pub(crate) prev_huf: Option<&'a PrevHufTable>,
    pub(crate) prev_fse: &'a FseEntropy,
    pub(crate) first_block: bool,
}

/// Finalizes the block: appends trailing literals, runs the decode-simulation
/// repair pass, mutates the retained history, and rotates saved offsets.
pub(crate) fn finish_block(
    state: &mut DoubleFastState<'_>,
    history: &mut SharedUpdates<'_>,
    ctx: &mut BlockEncodingCtx<'_>,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) {
    ctx.probe_body.clear();
    if state.anchor < ctx.iend {
        ctx.literals
            .extend_from_slice(&ctx.data[state.anchor as usize..ctx.iend as usize]);
    }
    // Decode simulation + repcode repair pass (C `ZSTD_seqStore_resolveOffCodes`):
    // replaces invalid repcodes in the seqStore with the compression-resolved
    // plain offsets, and yields the decode-simulated rep history (dRep) the
    // decoder would reconstruct from the emitted seqs.
    let initial_rep = *history.offset;
    let d_rep = resolve_off_codes(ctx.sequences, initial_rep);
    // Only a compressed block mutates the retained history (C:
    // `ZSTD_compressSeqStore_singleBlock` resets dRep to dRepOriginal on raw/RLE
    // emission). The matcher doesn't know whether the caller will compress this
    // block, so it replays `finish_compressed`'s decision: `Ok` alone is not
    // enough, since `encode_compressed_body` also returns `Ok` for the
    // raw-fallback section. The probe must use the same previous entropy
    // tables and per-block `first_block` as `finish_compressed` — a repeat
    // table changes `section.size`/`probe_body.len()` (mintc, Huffman/FSE
    // reuse), so `None`/`default` can flip the compressed/raw/RLE decision.
    let block_data = &ctx.data[ctx.block_start as usize..ctx.block_end as usize];
    let first_block = ctx.first_block;
    let body_ctx = EncodeBodyCtx {
        params: ctx.params,
        prev_huf: ctx.prev_huf,
        prev_fse: ctx.prev_fse,
        max_block_size: ctx.max_block_size,
        entropy,
        sequences: seq_scratch,
    };
    let compressed = match encode_compressed_body(
        block_data,
        ctx.literals,
        ctx.sequences,
        ctx.probe_body,
        body_ctx,
    ) {
        Ok(section) => {
            let is_rle = !first_block
                && section.size < RLE_MAX_LENGTH
                && !block_data.is_empty()
                && block_data.iter().all(|&b| b == block_data[0]);
            !is_rle
                && !section.declined
                && section.size
                    < block_data
                        .len()
                        .saturating_sub(min_gain(block_data.len(), ctx.params.strategy))
                && ctx.probe_body.len() < block_data.len()
        }
        Err(_) => false,
    };
    if compressed {
        history.offset[0] = d_rep[0];
        history.offset[1] = d_rep[1];
        // rep[2] is never carried forward: C's single-block path never calls
        // `resolveOffCodes` and `_cleanup` never writes rep[2] (rep[0..1] only),
        // so the inherited rep[2] (repStartValue[2] = 8) is carried unchanged.
        // (L2)
    }
    // _cleanup (C zstd_double_fast.c:241-251): rotate saved offsets. The
    // rotation moves offsetSaved1 into offsetSaved2 when offset_1 became
    // valid during this block. The next block is still handed the decode-sim
    // history above (deliberately replacing the matcher's raw cleanup rep,
    // see the 3.4.5 decode-history design); offsetSaved1/2 are block-local and
    // never leaked into the next block, matching C's fresh per-block init.
    cleanup_offsets(state);
    *history.offset_saved = state.offset_saved;
}

/// Clamps rep offsets beyond the window (C init); saves the overflow into saved1/2.
pub(crate) fn clamp_rep_offsets(
    offset: &mut [u32; 2],
    offset_saved: &mut [u32; 2],
    ip: usize,
    window_size: usize,
) -> Result<(), Error> {
    let window_low = ip.saturating_sub(window_size);
    let max_rep = ip - window_low;
    if offset[1] > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
        offset_saved[1] = offset[1];
        offset[1] = 0;
    }
    if offset[0] > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
        offset_saved[0] = offset[0];
        offset[0] = 0;
    }
    Ok(())
}

/// The outer double-fast match loop (C `ZSTD_compressBlock_doubleFast_noDict_generic`).
pub(crate) fn run_outer(
    state: &mut DoubleFastState<'_>,
    ip: &mut u32,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
    data: &[u8],
    hlog_long: u8,
    prefix_start: u32,
) -> Result<(), Error> {
    'outer: loop {
        let mut step = 1u32;
        let mut next_step = *ip + K_STEP_INCR;
        let mut ip1 = *ip + step;
        if ip1 > state.ilimit {
            break 'outer;
        }

        let long_mask = state.hash_long.len().saturating_sub(1);
        let small_mask = state.hash_small.len().saturating_sub(1);

        loop {
            // One 8-byte load for the current position — reused for the long hash,
            // the small hash (LE views) and the native-endian comparisons.
            let Some(&cur_bytes) = data.get(*ip as usize..).and_then(|s| s.first_chunk::<8>())
            else {
                break 'outer;
            };
            let cur64 = u64::from_ne_bytes(cur_bytes);
            let cur32 = u32::from_ne_bytes(*cur_bytes.first_chunk::<4>().unwrap_or(&[0; 4]));
            let cur_le = u64::from_le_bytes(cur_bytes);
            let u32_le = u32::from_le_bytes(*cur_bytes.first_chunk::<4>().unwrap_or(&[0; 4]));

            let hl0 = hash_value_from_le(cur_le, 0, MinMatch::MinMatch8, hlog_long) as usize;
            let long_idx0 = state.hash_long[hl0 & long_mask];
            let dict_long_idx0 = dict_long_lookup(state.dict_long, cur_le, state.dict_hlog_long);
            let hs0 = hash_value_from_le(cur_le, u32_le, state.mls, state.hlog_small) as usize;
            let small_idx0 = state.hash_small[hs0 & small_mask];
            let dict_small_idx0 = dict_small_lookup(
                state.dict_small,
                cur_le,
                u32_le,
                state.mls,
                state.dict_hlog_small,
            );
            let curr = *ip;
            state.hash_long[hl0 & long_mask] = curr;
            state.hash_small[hs0 & small_mask] = curr;

            if state.check_repcode(sequences, literals, data, ip, curr)? {
                continue 'outer;
            }

            let Some(&ip1_bytes) = data.get(ip1 as usize..).and_then(|s| s.first_chunk::<8>())
            else {
                break;
            };
            let hl1 = hash_value_from_le(
                u64::from_le_bytes(ip1_bytes),
                0,
                MinMatch::MinMatch8,
                hlog_long,
            ) as usize;
            let ip1_native = u64::from_ne_bytes(ip1_bytes);

            let mut match_ctx = MatchSearchCtx {
                sequences,
                literals,
                ip,
                ip1,
                hl1,
                prefix_start,
                step,
                curr,
                cur64,
                cur32,
                ip1_native,
            };

            if state.check_long_match(&mut match_ctx, long_idx0, dict_long_idx0)? {
                continue 'outer;
            }

            let idx_l1 = state.hash_long[hl1 & long_mask];
            let dict_idx_l1 = dict_long_lookup(
                state.dict_long,
                u64::from_le_bytes(ip1_bytes),
                state.dict_hlog_long,
            );

            if state.check_short_match(
                &mut match_ctx,
                small_idx0,
                idx_l1,
                dict_small_idx0,
                dict_idx_l1,
            )? {
                continue 'outer;
            }

            if ip1 >= next_step {
                step += 1;
                next_step += K_STEP_INCR;
            }
            *ip = ip1;
            ip1 += step;

            if ip1 > state.ilimit {
                break;
            }
        }
        break 'outer;
    }
    Ok(())
}

/// Inputs for [`init_double_fast_state`]: the per-segment
/// [`DoubleFastSegmentInput`] subset the
/// init needs (frame range, params, the four job tables, dict flags and
/// the shared state). `params`/`dict_params`/`shared` use `'b`, the
/// data/tables `'a` (the state borrows the tables for `'a`).
pub(crate) struct DoubleFastInitInput<'a, 'b> {
    pub(crate) data: &'a [u8],
    pub(crate) block_start: u32,
    pub(crate) block_end: u32,
    pub(crate) prefix_len: u32,
    pub(crate) dict_prefix: bool,
    pub(crate) params: &'b CParams,
    pub(crate) long_table: &'a mut Vec<u32>,
    pub(crate) small_table: &'a mut Vec<u32>,
    pub(crate) dict_long_table: &'a mut Vec<u32>,
    pub(crate) dict_small_table: &'a mut Vec<u32>,
    pub(crate) dict_params: Option<&'b CParams>,
    pub(crate) attach: bool,
    pub(crate) input_wrap: bool,
    pub(crate) shared: &'b mut DoubleFastShared,
}

/// Inputs for [`init_tables`]: the job tables, prefix range, hash logs,
/// dict flags and shared state used by the once-per-job initialization.
pub(crate) struct TableInitInput<'a, 'b> {
    pub(crate) data: &'a [u8],
    pub(crate) prefix_len: u32,
    pub(crate) hlog_long: u8,
    pub(crate) hlog_small: u8,
    pub(crate) mls: MinMatch,
    pub(crate) long_table: &'a mut Vec<u32>,
    pub(crate) small_table: &'a mut Vec<u32>,
    pub(crate) dict_long_table: &'a mut Vec<u32>,
    pub(crate) dict_small_table: &'a mut Vec<u32>,
    pub(crate) dict_params: Option<&'b CParams>,
    pub(crate) attach: bool,
    pub(crate) hash_read_size_u32: u32,
    pub(crate) shared: &'b mut DoubleFastShared,
}

/// Job-level table initialization (once per job): sizes the main tables,
/// derives the dict hash logs, then either fills the dict tables (`attach`)
/// or seeds the main tables with prefix positions. Returns the dict hash
/// logs. Preserves the `shared.initialized` gate and the `shared.offset`
/// seeding in each branch.
pub(crate) fn init_tables(input: TableInitInput<'_, '_>) -> (u8, u8) {
    let TableInitInput {
        data,
        prefix_len,
        hlog_long,
        hlog_small,
        mls,
        long_table,
        small_table,
        dict_long_table,
        dict_small_table,
        dict_params,
        attach,
        hash_read_size_u32,
        shared,
    } = input;
    // Job-level initialization (once per job). Non-first MT jobs (prefix
    // loaded) mirror the C reference worker path: rep=[0,0,0]
    // (`ZSTD_invalidateRepCodes`), forceMaxWindow=true (loadedDictEnd=0,
    // no ext-dict semantics), deterministicRefPrefix=0 (prefix treated as
    // raw content). Only the no-prefix case keeps the repStartValue
    // seeding from `new`.
    ensure_table_size(long_table, hlog_long);
    ensure_table_size(small_table, hlog_small);
    let (dict_hlog_long, dict_hlog_small) = match dict_params {
        Some(d) => (d.hash_log.get(), d.chain_log.get()),
        None => (hlog_long, hlog_small),
    };
    if attach {
        ensure_table_size(dict_long_table, dict_hlog_long);
        ensure_table_size(dict_small_table, dict_hlog_small);
        if !shared.initialized {
            shared.offset = REP_START;
            // Build the dict tables (C `ZSTD_fillDoubleHashTableForCDict`,
            // dtlm_full: every position, tagged indices via
            // `ZSTD_writeTaggedIndex`).
            let fi_end = prefix_len.saturating_sub(hash_read_size_u32);
            let mut ip = 0u32;
            while ip + 2 <= fi_end {
                for i in 0..3u32 {
                    let ip_i = ip + i;
                    let lg_full = hash_ptr(
                        &data[ip_i as usize..],
                        dict_hlog_long + 8,
                        MinMatch::MinMatch8,
                    );
                    let lg_bucket = (lg_full >> 8) as usize;
                    if i == 0 {
                        let sm_full = hash_ptr(&data[ip_i as usize..], dict_hlog_small + 8, mls);
                        dict_small_table[(sm_full >> 8) as usize] =
                            ip_i.checked_shl(8).map_or(0, |v| v | (sm_full & 255));
                    }
                    if i == 0 || dict_long_table[lg_bucket] == 0 {
                        dict_long_table[lg_bucket] =
                            ip_i.checked_shl(8).map_or(0, |v| v | (lg_full & 255));
                    }
                }
                ip += 3;
            }
            shared.initialized = true;
        }
    } else if !shared.initialized {
        if prefix_len > 0 {
            shared.offset = [0; REP_START_LEN as usize];
            // Seed the hash tables with prefix positions (C fill loop,
            // `ip + 2 <= iend`, dtlm=fast → extras skipped; iend =
            // prefix_len - HASH_READ_SIZE as `end - HASH_READ_SIZE`).
            let fi_end = prefix_len.saturating_sub(hash_read_size_u32);
            let mut ip = 0u32;
            while ip + 2 <= fi_end {
                let lg = hash_long(&data[ip as usize..], hlog_long);
                let ls = hash_small(&data[ip as usize..], hlog_small, mls);
                long_table[lg] = ip;
                small_table[ls] = ip;
                ip += 3;
            }
        }
        shared.initialized = true;
    }
    (dict_hlog_long, dict_hlog_small)
}

/// Job-level table initialization (once per job) plus per-block state
/// construction. Returns `(state, ip, prefix_start, hlog_long, iend)`.
pub(crate) fn init_double_fast_state<'a>(
    input: DoubleFastInitInput<'a, '_>,
) -> Result<(DoubleFastState<'a>, u32, u32, u8, u32), Error> {
    let DoubleFastInitInput {
        data,
        block_start,
        block_end,
        prefix_len,
        dict_prefix,
        params,
        long_table,
        small_table,
        dict_long_table,
        dict_small_table,
        dict_params,
        attach,
        input_wrap,
        shared,
    } = input;
    let hlog_long = params.hash_log.get();
    let hlog_small = params.chain_log.get();
    let mls = params.min_match;
    // window_log <= 31, so the shift fits u32.
    let window_size =
        u32::try_from(1usize << params.window_log.get()).map_err(|_| Error::InvalidBlock)?;
    let hash_read_size_u32 = u32::try_from(HASH_READ_SIZE).map_err(|_| Error::InvalidBlock)?;

    let (dict_hlog_long, dict_hlog_small) = init_tables(TableInitInput {
        data,
        prefix_len,
        hlog_long,
        hlog_small,
        mls,
        long_table,
        small_table,
        dict_long_table,
        dict_small_table,
        dict_params,
        attach,
        hash_read_size_u32,
        shared,
    });

    let iend = block_end;
    let ilimit = iend.saturating_sub(hash_read_size_u32);
    let prefix_start = iend.saturating_sub(window_size);
    // Dictionary still within the window (C `loadedDictEnd` not yet
    // invalidated): extDict bounds apply, not the noDict window bound.
    let dict_valid = prefix_len > 0 && dict_prefix && prefix_start <= prefix_len;

    let mut state = DoubleFastState {
        data,
        hash_long: long_table,
        hash_small: small_table,
        anchor: block_start,
        offset: [shared.offset[0], shared.offset[1]],
        offset_saved: [0, 0],
        hlog_long,
        hlog_small,
        mls,
        iend,
        ilimit,
        prefix_len,
        dict_valid,
        attach,
        dict_hlog_long,
        dict_hlog_small,
        dict_long: dict_long_table,
        dict_small: dict_small_table,
    };
    let ip = if dict_valid {
        block_start
    } else {
        block_start + u32::from(block_start == prefix_start)
    };
    // Dict-valid rep clamp uses low bound 0 (max_rep = ip). A buffered
    // `inBuff` wrap makes the segment non-contiguous: C `dictLimit` jumps to
    // the previous segment end, so the low bound is `block_start`
    // (max_rep = ip - block_start). Otherwise the low bound is the window
    // floor (`ip - window_size`, C `dictLimit` after `enforceMaxDist`).
    // `clamp_rep_offsets` is shared with `fast` (usize); convert losslessly.
    let clamp_window = if dict_valid {
        ip as usize
    } else if input_wrap {
        (ip as usize).saturating_sub(block_start as usize)
    } else {
        window_size as usize
    };
    clamp_rep_offsets(
        &mut state.offset,
        &mut state.offset_saved,
        ip as usize,
        clamp_window,
    )?;
    Ok((state, ip, prefix_start, hlog_long, iend))
}

/// Runs the double-fast matchfinder on one block and returns `(literals, sequences)`.
pub(crate) fn double_fast_sequences(
    input: DoubleFastSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let DoubleFastSegmentInput {
        data,
        block_start,
        block_end,
        prefix_len,
        params,
        long_table,
        small_table,
        shared,
        max_block_size,
        entropy,
        seq_scratch,
        probe_body,
        prev_huf,
        prev_fse,
        flags:
            DoubleFastSegmentFlags {
                first_block,
                dict_prefix,
                attach,
            },
        dict_params,
        dict_long_table,
        dict_small_table,
        input_wrap,
    } = input;
    if block_end <= block_start {
        return Ok(());
    }

    // Entry conversion: absolute positions feed `u32` tables, so convert
    // once here (checked; absolute frame positions are not bounded by
    // BLOCKSIZE_MAX, only by the frame length).
    let block_start_u32 = u32::try_from(block_start).map_err(|_| Error::InvalidBlock)?;
    let block_end_u32 = u32::try_from(block_end).map_err(|_| Error::InvalidBlock)?;
    let prefix_len_u32 = u32::try_from(prefix_len).map_err(|_| Error::InvalidBlock)?;

    let (mut state, mut ip, prefix_start, hlog_long, iend) =
        init_double_fast_state(DoubleFastInitInput {
            data,
            block_start: block_start_u32,
            block_end: block_end_u32,
            prefix_len: prefix_len_u32,
            dict_prefix,
            params,
            long_table,
            small_table,
            dict_long_table,
            dict_small_table,
            dict_params: dict_params.as_ref(),
            attach,
            input_wrap,
            shared,
        })?;

    literals.clear();
    sequences.clear();

    run_outer(
        &mut state,
        &mut ip,
        literals,
        sequences,
        data,
        hlog_long,
        prefix_start,
    )?;

    let mut history = SharedUpdates {
        offset: &mut shared.offset,
        offset_saved: &mut shared.offset_saved,
    };
    finish_block(
        &mut state,
        &mut history,
        &mut BlockEncodingCtx {
            data,
            block_start: block_start_u32,
            block_end: block_end_u32,
            params: *params,
            iend,
            max_block_size,
            literals,
            sequences,
            probe_body,
            prev_huf,
            prev_fse,
            first_block,
        },
        entropy,
        seq_scratch,
    );

    Ok(())
}
