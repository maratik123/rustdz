//! Row-based lazy/lazy2 matchfinders — faithful port of the C reference
//! `ZSTD_compressBlock_lazy_generic` (`search_rowHash`, `ZSTD_noDict`) with
//! depth=1 (lazy) and depth=2 (lazy2), driven by the same row tables as the
//! greedy row port (`greedy_row.rs`): salted hash, SWAR `row_get_match_mask`,
//! hash cache, `row_update_internal`, `RowFindBestMatch`.
//!
//! Positions are absolute (`start`/`end` are frame indices); the hash/tag
//! tables live at absolute offsets relative to `base = 0`. `hash_table` is
//! owned by the caller (persisted per job) and resized only when empty; the
//! tag table and hash cache are created fresh per call (mirrors the greedy
//! row scaffold limitation). Prefix seeding mirrors C's row path
//! (`ZSTD_row_update`, useCache=0).
#![expect(
    clippy::cast_possible_truncation,
    reason = "row positions/tags are bounded by the fixed table dimensions"
)]
#![expect(
    clippy::too_many_arguments,
    reason = "mirrors the C row matchfinder signatures"
)]
#![expect(
    clippy::ptr_arg,
    reason = "the public signature is pinned by the TDD tests (&mut Vec)"
)]

use crate::common::offset_to_offbase;
use crate::compress::match_common::{
    OFFSET_BASE_CANDIDATE, drain_repcodes, emit_sequence, repcode_first_match, repcode_match_at,
};
use crate::compress::params::MinMatch::{MinMatch4, MinMatch6};
use crate::compress::params::{CParams, MinMatch};
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::greedy::{
    K_LAZY_SKIPPING_STEP, K_SEARCH_STRENGTH, backtrack_offset_match, gain, lazy_repcode_at,
};
use crate::compress::strategy::greedy_row::{
    HASH_READ_SIZE, REPCODE1_TO_OFFBASE, ROW_HASH_CACHE_SIZE, fill_hash_cache, row_find_best_match,
    row_update_internal_impl,
};
use crate::error::Error;

/// Shared row-lazy/lazy2 implementation (depth 1 or 2).
fn lazy_row_generic(
    data: &[u8],
    start: usize,
    end: usize,
    prefix_len: usize,
    rep: &mut [u32; 3],
    next_to_update: &mut usize,
    params: &CParams,
    hash_table: &mut Vec<u32>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
    depth: u8,
) -> Result<(), Error> {
    let mls = params.min_match.clamp(MinMatch4, MinMatch6);
    let window_size = 1usize << params.window_log.get();
    let iend = end;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE + ROW_HASH_CACHE_SIZE);
    let row_log = params.search_log.get().clamp(4, 6);
    let row_entries = 1usize << row_log;
    let row_mask = row_entries - 1;
    let row_hash_log = params.hash_log.get().saturating_sub(row_log);
    let row_hash_log_plus = row_hash_log + 8;
    let mut anchor = start;

    let was_empty = hash_table.is_empty();
    if was_empty {
        hash_table.resize(1usize << params.hash_log.get(), 0);
    }
    let mut tag_table = vec![0u8; 1usize << params.hash_log.get()];

    // Prefix seeding, once per job: mirrors C loadDictionaryContent's row
    // path (memset tagTable + ZSTD_row_update(iend - HASH_READ_SIZE)),
    // useCache=0. Fresh tag table implies the memset.
    if was_empty && prefix_len > 0 {
        let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        let mut hash_cache = [0u32; ROW_HASH_CACHE_SIZE];
        row_update_internal_impl(
            hash_table,
            &mut tag_table,
            &mut hash_cache,
            data,
            mls,
            row_hash_log_plus,
            row_log,
            row_mask,
            0,
            fi_end,
            false,
            0u64,
        );
        *next_to_update = prefix_len;
    }
    let mut next_to_update_local = *next_to_update;

    // Initial noDict fixup (before the match loop). Mirrors C
    // `ip = istart + (dictAndPrefixLength == 0)`.
    let mut ip = if start == prefix_len {
        start + 1
    } else {
        start
    };
    let mut offset = [rep[0], rep[1]];

    // C init clamp (noDict): save pre-clamp offsets that fall outside the
    // window, then null them out.
    let mut offset_saved1 = 0u32;
    let mut offset_saved2 = 0u32;
    let window_low = ip.saturating_sub(window_size);
    let max_rep = ip - window_low;
    if offset[1] as usize > max_rep {
        offset_saved2 = offset[1];
        offset[1] = 0;
    }
    if offset[0] as usize > max_rep {
        offset_saved1 = offset[0];
        offset[0] = 0;
    }

    let mut lazy_skipping = false;
    let mut hash_cache = [0u32; ROW_HASH_CACHE_SIZE];

    // Initial hash-cache fill (C: ZSTD_row_fillHashCache before the loop).
    fill_hash_cache(
        data,
        &mut hash_cache,
        next_to_update_local,
        ilimit,
        row_hash_log_plus,
        mls,
        0u64,
    );

    while ip < ilimit {
        let mut offbase = REPCODE1_TO_OFFBASE;
        let mut start_ = ip + 1;

        // repcode check (noDict). depth>=1: does NOT store immediately.
        let mut match_length = repcode_first_match(data, ip, offset[0], iend);

        // first search (depth 0)
        let (ml, offbase_found) = row_find_best_match(
            data,
            ip,
            iend,
            hash_table,
            &mut tag_table,
            &mut hash_cache,
            0u64,
            row_log,
            row_hash_log_plus,
            mls,
            params.search_log.get(),
            params.window_log.get(),
            lazy_skipping,
            &mut next_to_update_local,
        );
        if ml > match_length {
            match_length = ml;
            start_ = ip;
            offbase = offbase_found;
        }

        if match_length < 4 {
            let step = ((ip - anchor) >> K_SEARCH_STRENGTH) + 1;
            ip += step;
            lazy_skipping = step > K_LAZY_SKIPPING_STEP;
            continue;
        }

        // depth>=1 lazy loop: find a better solution ahead of ip
        while ip < ilimit {
            ip += 1;
            // repcode search at ip
            lazy_repcode_at(
                data,
                ip,
                offset[0],
                iend,
                &mut match_length,
                &mut offbase,
                &mut start_,
            )?;
            // search at ip
            let (ml2, ofb_candidate) = row_find_best_match(
                data,
                ip,
                iend,
                hash_table,
                &mut tag_table,
                &mut hash_cache,
                0u64,
                row_log,
                row_hash_log_plus,
                mls,
                params.search_log.get(),
                params.window_log.get(),
                false,
                &mut next_to_update_local,
            );
            let gain2 = gain(
                ml2,
                4,
                if ofb_candidate == u32::MAX {
                    OFFSET_BASE_CANDIDATE
                } else {
                    ofb_candidate
                },
                0,
            )?;
            let gain1 = gain(match_length, 4, offbase, 4)?;
            if ml2 >= 4 && gain2 > gain1 {
                match_length = ml2;
                offbase = ofb_candidate;
                start_ = ip;
                continue;
            }
            // depth==2: one extra step inside the same loop
            if depth >= 2 && ip < ilimit {
                ip += 1;
                // repcode search at ip
                let ml_rep = repcode_match_at(data, ip, offset[0], iend);
                if ml_rep > 0 {
                    let gain2 = i32::try_from(ml_rep).map_err(|_| Error::InvalidBlock)? * 4;
                    let gain1 = gain(match_length, 4, offbase, 1)?;
                    if ml_rep >= 4 && gain2 > gain1 {
                        match_length = ml_rep;
                        offbase = 1;
                        start_ = ip;
                    }
                }
                // search at ip
                let (ml2, ofb_candidate) = row_find_best_match(
                    data,
                    ip,
                    iend,
                    hash_table,
                    &mut tag_table,
                    &mut hash_cache,
                    0u64,
                    row_log,
                    row_hash_log_plus,
                    mls,
                    params.search_log.get(),
                    params.window_log.get(),
                    false,
                    &mut next_to_update_local,
                );
                let gain2 = gain(
                    ml2,
                    4,
                    if ofb_candidate == u32::MAX {
                        OFFSET_BASE_CANDIDATE
                    } else {
                        ofb_candidate
                    },
                    0,
                )?;
                let gain1 = gain(match_length, 4, offbase, 7)?;
                if ml2 >= 4 && gain2 > gain1 {
                    match_length = ml2;
                    offbase = ofb_candidate;
                    start_ = ip;
                    continue;
                }
            }
            break;
        }

        // catch up (offset-based only)
        backtrack_offset_match(
            data,
            anchor,
            &mut start_,
            offbase,
            &mut match_length,
            &mut offset,
        );

        anchor = emit_sequence(
            literals,
            sequences,
            data,
            anchor,
            start_,
            offbase,
            match_length,
        )?;
        ip = anchor;
        if lazy_skipping {
            // Refill the hash cache (C: ZSTD_row_fillHashCache).
            fill_hash_cache(
                data,
                &mut hash_cache,
                next_to_update_local,
                ilimit,
                row_hash_log_plus,
                mls,
                0u64,
            );
            lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        ip = drain_repcodes(data, ilimit, iend, ip, &mut offset, sequences)?;
        anchor = ip;
    }

    // Write back the wrapper-owned state.
    *next_to_update = next_to_update_local;

    // C: rotate the saved offsets when offset_1 became valid again.
    let offset_saved2 = if offset_saved1 != 0 && offset[0] != 0 {
        offset_saved1
    } else {
        offset_saved2
    };
    rep[0] = if offset[0] != 0 {
        offset[0]
    } else {
        offset_saved1
    };
    rep[1] = if offset[1] != 0 {
        offset[1]
    } else {
        offset_saved2
    };

    // Return the last literals size (pending run) — not stored in seqs.
    literals.extend_from_slice(&data[anchor..iend]);
    Ok(())
}

/// Row-lazy sequences (depth=1, `search_rowHash`, noDict).
#[expect(
    clippy::too_many_arguments,
    reason = "threads per-segment absolute positioning + wrapper-owned rep/next_to_update"
)]
#[expect(
    clippy::too_many_lines,
    reason = "keeps the C ZSTD_compressBlock_lazy_generic loop body verbatim"
)]
pub(crate) fn lazy_row_sequences(
    data: &[u8],
    start: usize,
    end: usize,
    prefix_len: usize,
    rep: &mut [u32; 3],
    next_to_update: &mut usize,
    params: &CParams,
    hash_table: &mut Vec<u32>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    lazy_row_generic(
        data,
        start,
        end,
        prefix_len,
        rep,
        next_to_update,
        params,
        hash_table,
        literals,
        sequences,
        1,
    )
}

/// Row-lazy2 sequences (depth=2, `search_rowHash`, noDict).
#[expect(
    clippy::too_many_arguments,
    reason = "threads per-segment absolute positioning + wrapper-owned rep/next_to_update"
)]
#[expect(
    clippy::too_many_lines,
    reason = "keeps the C ZSTD_compressBlock_lazy_generic loop body verbatim"
)]
pub(crate) fn lazy2_row_sequences(
    data: &[u8],
    start: usize,
    end: usize,
    prefix_len: usize,
    rep: &mut [u32; 3],
    next_to_update: &mut usize,
    params: &CParams,
    hash_table: &mut Vec<u32>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    lazy_row_generic(
        data,
        start,
        end,
        prefix_len,
        rep,
        next_to_update,
        params,
        hash_table,
        literals,
        sequences,
        2,
    )
}
