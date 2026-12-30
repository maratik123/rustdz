//! Row-based lazy/lazy2 matchfinders — faithful port of the C reference
//! `ZSTD_compressBlock_lazy_generic` (`search_rowHash`, `ZSTD_noDict`) with
//! depth=1 (lazy) and depth=2 (lazy2), driven by the shared row core
//! (`row.rs`): salted hash, SWAR `row_get_match_mask`,
//! hash cache, `row_update_internal`, `RowFindBestMatch`.
//!
//! Positions are absolute (`start`/`end` are frame indices); the hash/tag
//! tables live at absolute offsets relative to `base = 0`. The tag table is
//! caller-owned and persist per job (mirrors C `matchState`); the 8-entry
//! hash cache is a caller-owned fixed array;
//! `hash_table` is caller-owned (resized only when empty).
//! Prefix seeding mirrors C's row path (`ZSTD_row_update`, useCache=0).
use super::common::{
    K_LAZY_SKIPPING_STEP, K_SEARCH_STRENGTH, OFFSET_BASE_CANDIDATE, backtrack_offset_match,
    drain_repcodes, emit_sequence, gain, lazy_repcode_at, repcode_first_match, repcode_match_at,
    write_back,
};
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::greedy_row::REPCODE1_TO_OFFBASE;
use crate::compress::strategy::row::{RowCtx, RowSegmentInput, init_row_segment};
use crate::error::Error;

/// Search depth-1 lazy loop for the row matchfinder: find a better solution
/// ahead of `ip` (depth==1), or one extra step (depth==2). Returns
/// (`match_length`, `offbase`, `start_`) times ip at the end.
struct RowLazyCtx<'a> {
    frame: &'a [u8],
    ilimit: usize,
    iend: usize,
    offset: [u32; 2],
    lazy_skipping: bool,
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
        let (ml2, ofb_candidate) = state.find_best_match(ip, ctx.iend, ctx.lazy_skipping)?;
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
            let (ml2, ofb_candidate) = state.find_best_match(ip, ctx.iend, ctx.lazy_skipping)?;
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
    input: RowSegmentInput<'_>,
    depth: u8,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let init = init_row_segment(input)?;
    let frame = init.frame;
    let iend = init.iend;
    let ilimit = init.ilimit;
    let mut anchor = init.anchor;
    let mut ip = init.ip;
    let mut offset = init.offset;
    let offset_saved1 = init.offset_saved1;
    let offset_saved2 = init.offset_saved2;
    let mut lazy_skipping = init.lazy_skipping;
    let hash_salt = init.hash_salt;
    let hash_salt_entropy = init.hash_salt_entropy;
    let mut state = init.state;

    while ip < ilimit {
        let mut offbase = REPCODE1_TO_OFFBASE;
        let mut start_ = ip + 1;

        // repcode check (noDict). depth>=1: does NOT store immediately.
        let mut match_length = repcode_first_match(frame, ip, offset[0], iend);

        // first search (depth 0)
        let (ml, offbase_found) = state.find_best_match(ip, iend, lazy_skipping)?;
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
            lazy_skipping,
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
            state.fill_hash_cache(
                state.next_to_update,
                u32::try_from(ilimit).map_err(|_| Error::InvalidBlock)?,
            );
            lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        ip = drain_repcodes(frame, ilimit, iend, ip, &mut offset, sequences)?;
        anchor = ip;
    }

    write_back(
        init.rep,
        init.next_to_update,
        state.next_to_update as usize,
        offset,
        offset_saved1,
        offset_saved2,
    );
    // Carry the accumulated entropy (and the unchanged salt) to the next
    // segment/block of the job, mirroring C `matchState` persistence.
    *hash_salt = state.hash_salt;
    *hash_salt_entropy = state.hash_salt_entropy;

    // Return the last literals size (pending run) — not stored in seqs.
    literals.extend_from_slice(&frame[anchor..iend]);
    Ok(())
}

/// Row-lazy sequences (depth=1, `search_rowHash`, noDict).
pub(crate) fn lazy_row_sequences(
    input: RowSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    lazy_row_generic(input, 1, literals, sequences)
}

/// Row-lazy2 sequences (depth=2, `search_rowHash`, noDict).
pub(crate) fn lazy2_row_sequences(
    input: RowSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    lazy_row_generic(input, 2, literals, sequences)
}

#[cfg(test)]
mod lazy_row_lazy_skipping_tests {
    use super::*;
    use crate::common::RepHistory;
    use crate::compress::params::CParams;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::compress::strategy::row::RowSegmentInput;
    use crate::parameters::Strategy;

    // The first search at `P` finds a short match (20) via `A`; the depth
    // search at `P + 1` must find the long match (64) via `B + 1`. The
    // `P` search is in lazy-skipping mode (anchor 1220, `P - anchor >= 2048`),
    // so the hash cache is stale and the depth search must compute the
    // hash directly instead of reading the cache. A `false` flag reads a
    // foreign hash and misses the long match.
    #[test]
    fn depth_search_after_lazy_skipping_uses_lazy_skipping() {
        use rand_core::{Rng, SeedableRng};
        use rand_xoshiro::SplitMix64;
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let mut frame = Vec::new();
        while frame.len() < 4000 {
            frame.extend_from_slice(&rng.next_u64().to_le_bytes());
        }
        frame.truncate(4000);
        let shared: [u8; 19] = [
            10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
        ];
        // A: 200, shared, 201
        frame[100] = 200;
        frame[101..120].copy_from_slice(&shared);
        frame[120] = 201;
        // B: 202, shared, 203, then 30..73
        frame[1200] = 202;
        frame[1201..1220].copy_from_slice(&shared);
        frame[1220] = 203;
        for (idx, byte) in (30..74u8).enumerate() {
            frame[1221 + idx] = byte;
        }
        frame[1265] = 254;
        // P: A[0], shared, B[20..64]
        frame[3373] = 200;
        frame[3374..3393].copy_from_slice(&shared);
        frame[3393] = 203;
        for (idx, byte) in (30..74u8).enumerate() {
            frame[3394 + idx] = byte;
        }
        frame[3439] = 255;

        for strategy in [Strategy::Lazy, Strategy::Lazy2] {
            let f = if strategy == Strategy::Lazy {
                lazy_row_sequences
            } else {
                lazy2_row_sequences
            };
            let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, strategy);
            let mut literals = Vec::new();
            let mut sequences = Vec::new();
            let mut rep = RepHistory::new();
            let mut next_to_update = 0usize;
            let mut hash_salt = crate::compress::strategy::row::FIRST_HASH_SALT;
            let mut hash_salt_entropy = 0u32;
            f(
                RowSegmentInput {
                    frame: &frame,
                    start: 0,
                    end: frame.len(),
                    prefix_len: 0,
                    rep: &mut rep,
                    next_to_update: &mut next_to_update,
                    params: &params,
                    hash_table: &mut Vec::new(),
                    tag_table: &mut Vec::new(),
                    hash_cache: &mut [0u32; 8],
                    hash_salt: &mut hash_salt,
                    hash_salt_entropy: &mut hash_salt_entropy,
                    dict_params: None,
                    dict_hash_table: &mut Vec::new(),
                    dict_tag_table: &mut Vec::new(),
                },
                &mut literals,
                &mut sequences,
            )
            .expect("lazy row should succeed");
            // First sequence: depth match at 1201 via A+1 (19).
            // Second sequence: depth match at 3374 via B+1 (64), not the
            // first-search match at 3373 via A (20).
            assert_eq!(sequences.len(), 2);
            assert_eq!(sequences[0].literals_length, 1201);
            assert_eq!(sequences[0].off_base, 1103);
            assert_eq!(sequences[0].match_length, 19);
            assert_eq!(sequences[1].literals_length, 2154);
            assert_eq!(sequences[1].off_base, 2176);
            assert_eq!(sequences[1].match_length, 64);
        }
    }
}
