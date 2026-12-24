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
use crate::compress::match_common::{
    OFFSET_BASE_CANDIDATE, drain_repcodes, emit_sequence, repcode_first_match, repcode_match_at,
};
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::greedy::{
    K_LAZY_SKIPPING_STEP, K_SEARCH_STRENGTH, backtrack_offset_match, gain, lazy_repcode_at,
    write_back,
};
use crate::compress::strategy::greedy_row::{
    REPCODE1_TO_OFFBASE, ROW_HASH_CACHE_SIZE, RowCtx, init_row_segment,
};
use crate::error::Error;

/// Search depth-1 lazy loop for the row matchfinder: find a better solution
/// ahead of `ip` (depth==1), or one extra step (depth==2). Returns
/// (`match_length`, `offbase`, `start_`) times ip at the end.
struct RowLazyCtx<'a> {
    frame: &'a [u8],
    ilimit: usize,
    iend: usize,
    offset: [u32; 2],
}

fn row_depth1_loop(
    state: &mut RowCtx<'_>,
    ctx: &RowLazyCtx<'_>,
    depth: u8,
    ip: usize,
    match_length: &mut usize,
    offbase: &mut u32,
    start_: &mut usize,
) -> Result<(), Error> {
    let mut ip = ip;

    while ip < ctx.ilimit {
        ip += 1;
        // repcode search at ip
        lazy_repcode_at(
            ctx.frame,
            ip,
            ctx.offset[0],
            ctx.iend,
            &mut *match_length,
            &mut *offbase,
            &mut *start_,
        )?;
        // search at ip
        let (ml2, ofb_candidate) = state.find_best_match(ip, ctx.iend, false);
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
        let gain1 = gain(*match_length, 4, *offbase, 4)?;
        if ml2 >= 4 && gain2 > gain1 {
            *match_length = ml2;
            *offbase = ofb_candidate;
            *start_ = ip;
            continue;
        }
        // depth==2: one extra step inside the same loop
        if depth >= 2 && ip < ctx.ilimit {
            ip += 1;
            // repcode search at ip
            let ml_rep = repcode_match_at(ctx.frame, ip, ctx.offset[0], ctx.iend);
            if ml_rep > 0 {
                let gain2 = i32::try_from(ml_rep).map_err(|_| Error::InvalidBlock)? * 4;
                let gain1 = gain(*match_length, 4, *offbase, 1)?;
                if ml_rep >= 4 && gain2 > gain1 {
                    *match_length = ml_rep;
                    *offbase = 1;
                    *start_ = ip;
                }
            }
            // search at ip
            let (ml2, ofb_candidate) = state.find_best_match(ip, ctx.iend, false);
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
            let gain1 = gain(*match_length, 4, *offbase, 7)?;
            if ml2 >= 4 && gain2 > gain1 {
                *match_length = ml2;
                *offbase = ofb_candidate;
                *start_ = ip;
                continue;
            }
        }
        break;
    }

    Ok(())
}

fn lazy_row_generic(
    input: super::RowSegmentInput<'_>,
    depth: u8,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let hash_log = input.params.hash_log.get();
    let mut tag_table = vec![0u8; 1usize << hash_log];
    let mut hash_cache = [0u32; ROW_HASH_CACHE_SIZE];
    let init = init_row_segment(input, &mut tag_table, &mut hash_cache);
    let frame = init.frame;
    let iend = init.iend;
    let ilimit = init.ilimit;
    let mut anchor = init.anchor;
    let mut ip = init.ip;
    let mut offset = init.offset;
    let offset_saved1 = init.offset_saved1;
    let offset_saved2 = init.offset_saved2;
    let mut lazy_skipping = init.lazy_skipping;
    let mut state = init.state;

    while ip < ilimit {
        let mut offbase = REPCODE1_TO_OFFBASE;
        let mut start_ = ip + 1;

        // repcode check (noDict). depth>=1: does NOT store immediately.
        let mut match_length = repcode_first_match(frame, ip, offset[0], iend);

        // first search (depth 0)
        let (ml, offbase_found) = state.find_best_match(ip, iend, lazy_skipping);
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
        let ctx = RowLazyCtx {
            frame,
            ilimit,
            iend,
            offset,
        };
        row_depth1_loop(
            &mut state,
            &ctx,
            depth,
            ip,
            &mut match_length,
            &mut offbase,
            &mut start_,
        )?;

        // catch up (offset-based only)
        backtrack_offset_match(
            frame,
            anchor,
            &mut start_,
            offbase,
            &mut match_length,
            &mut offset,
        );

        anchor = emit_sequence(
            literals,
            sequences,
            frame,
            anchor,
            start_,
            offbase,
            match_length,
        )?;
        ip = anchor;
        if lazy_skipping {
            // Refill the hash cache (C: ZSTD_row_fillHashCache).
            state.fill_hash_cache(state.next_to_update, ilimit);
            lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        ip = drain_repcodes(frame, ilimit, iend, ip, &mut offset, sequences)?;
        anchor = ip;
    }

    write_back(
        init.rep,
        init.next_to_update,
        state.next_to_update,
        offset,
        offset_saved1,
        offset_saved2,
    );

    // Return the last literals size (pending run) — not stored in seqs.
    literals.extend_from_slice(&frame[anchor..iend]);
    Ok(())
}

/// Row-lazy sequences (depth=1, `search_rowHash`, noDict).
pub(crate) fn lazy_row_sequences(
    input: super::RowSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    lazy_row_generic(input, 1, literals, sequences)
}

/// Row-lazy2 sequences (depth=2, `search_rowHash`, noDict).
pub(crate) fn lazy2_row_sequences(
    input: super::RowSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    lazy_row_generic(input, 2, literals, sequences)
}
