//! Lazy2 matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_lazy_generic` (`zstd_lazy.c`, `depth=2`,
//! `search_hashChain`, `ZSTD_noDict`), i.e. the column-based hash-chain
//! matchfinder with depth-2 laziness.
//!
//! Differences from the greedy port (`greedy.rs`, depth=0):
//! - The repcode check at the top of the loop does not store immediately
//!   (C: `if (depth==0) goto _storeSequence`); instead it seeds `match_length`
//!   and the first search may overwrite it.
//! - A depth-1 inner loop re-searches one byte ahead (`ip++`) while the
//!   depth-1 gain (`ml*4 - highbit(offBase)`) beats the current solution
//!   (`matchLength*4 - highbit(offBase) + 4`), then breaks and stores.
//! - After the depth-1 search fails to improve, a depth-2 step re-searches one
//!   byte ahead again (`ip++`): repcode with `ml*4` vs.
//!   `matchLength*4 - highbit(offBase) + 1`, plain search with `ml*4 -
//!   highbit(offBase)` vs. `matchLength*4 - highbit(offBase) + 7`.
//!
//! Sequence store happens once per iteration (via the `_storeSequence` path),
//! after catch-up; the immediate repcode drain is unchanged.

use crate::error::Error;

use crate::compress::match_common::{
    OFFSET_BASE_CANDIDATE, drain_repcodes, emit_sequence, initial_repcode_fixup,
    repcode_first_match, repcode_match_at,
};
use crate::compress::params::CParams;
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::greedy::{
    ColumnState, K_LAZY_SKIPPING_STEP, K_SEARCH_STRENGTH, gain, lazy_catch_up, lazy_repcode_at,
};

/// Repcodes + search in the depth-2 lazy loop. Returns the updated
/// `(match_length, offbase, start)`.
struct LazySearchCtx<'a> {
    data: &'a [u8],
    ilimit: usize,
    iend: usize,
    mls: u8,
    offset_1: u32,
}

fn lazy_search(
    ctx: &LazySearchCtx<'_>,
    state: &mut ColumnState<'_>,
    ip: &mut usize,
    match_length: usize,
    offbase: u32,
    start: usize,
) -> Result<(usize, u32, usize), Error> {
    let mut match_length = match_length;
    let data = ctx.data;
    let ilimit = ctx.ilimit;
    let iend = ctx.iend;
    let mls = ctx.mls;
    let offset_1 = ctx.offset_1;
    let mut offbase = offbase;
    let mut start = start;
    while *ip < ilimit {
        *ip += 1;
        // repcode search at ip
        lazy_repcode_at(
            data,
            *ip,
            offset_1,
            iend,
            &mut match_length,
            &mut offbase,
            &mut start,
        )?;
        // search at ip
        let (ml2, ofb_candidate) = state.hc_find_best_match(*ip, iend, 3, mls);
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
            start = *ip;
            continue;
        }
        // depth==2: one extra step inside the same loop
        if *ip < ilimit {
            *ip += 1;
            // repcode search at ip
            let ml_rep = repcode_match_at(data, *ip, offset_1, iend);
            if ml_rep > 0 {
                let gain2 = i32::try_from(ml_rep).map_err(|_| Error::InvalidBlock)? * 4;
                let gain1 = gain(match_length, 4, offbase, 1)?;
                if ml_rep >= 4 && gain2 > gain1 {
                    match_length = ml_rep;
                    offbase = 1;
                    start = *ip;
                }
            }
            // search at ip
            let (ml2, ofb_candidate) = state.hc_find_best_match(*ip, iend, 3, mls);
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
                start = *ip;
                continue;
            }
        }
        break;
    }
    Ok((match_length, offbase, start))
}

/// Lazy2 matchfinder: ported `ZSTD_compressBlock_lazy_generic` with `depth=2`.
/// Returns `(literals, sequences)` where literals include the final pending
/// literal run, mirroring the greedy port contract.
pub(crate) fn lazy2_sequences(
    data: &[u8],
    params: &CParams,
    hash_table: &mut Vec<u32>,
    chain_table: &mut Vec<u32>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let total = data.len();
    let mls = params.min_match.get().clamp(4, 6);
    let window_size = 1usize << params.window_log.get();
    let iend = total;
    let ilimit = iend.saturating_sub(8);
    let anchor_start = 0usize;
    let mut anchor = anchor_start;

    // Initial noDict fixup (before the match loop). ip starts at 1.
    let mut ip = 1usize;
    let mut offset = initial_repcode_fixup(window_size, ip);

    let mut state = ColumnState::new(data, params, hash_table, chain_table);

    while ip < ilimit {
        let mut offbase = 1u32; // REPCODE1_TO_OFFBASE
        let mut start = ip + 1;

        // repcode check (noDict). depth!=0: does NOT store immediately.
        let mut match_length = repcode_first_match(data, ip, offset[0], iend);

        // first search (depth 0)
        let (ml, offbase_found) = state.hc_find_best_match(ip, iend, 3, mls);
        if ml > match_length {
            match_length = ml;
            start = ip;
            offbase = offbase_found;
        }

        if match_length < 4 {
            let step = ((ip - anchor) >> K_SEARCH_STRENGTH) + 1;
            ip += step;
            state.lazy_skipping = step > K_LAZY_SKIPPING_STEP;
            continue;
        }

        // depth>=1 lazy loop: find a better solution ahead of ip
        let ctx = LazySearchCtx {
            data,
            ilimit,
            iend,
            mls,
            offset_1: offset[0],
        };
        let (match_length_out, offbase_out, start_out) =
            lazy_search(&ctx, &mut state, &mut ip, match_length, offbase, start)?;
        match_length = match_length_out;
        offbase = offbase_out;
        start = start_out;

        // catch up (offset-based only)
        lazy_catch_up(
            data,
            anchor,
            &mut start,
            offbase,
            &mut match_length,
            &mut offset,
        );

        // store sequence
        anchor = emit_sequence(
            literals,
            sequences,
            data,
            anchor,
            start,
            offbase,
            match_length,
        )?;
        ip = anchor;
        if state.lazy_skipping {
            state.lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        ip = drain_repcodes(data, ilimit, iend, ip, &mut offset, sequences)?;
        anchor = ip;
    }

    literals.extend_from_slice(&data[anchor..iend]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU8;

    use super::*;
    use crate::test_util::{
        assert_expected_literals, assert_seqs_match, assert_stored_literals, parse_fixture,
    };

    /// The C reference fixture, generated by `target/zstd-ref/lazy2_probe.c`
    /// on the same 128-KiB deterministic block as the greedy fixture
    /// (splitmix64 seed 0x5EED), params: W17 / chainLog=15 / hashLog=16 /
    /// searchLog=2 / minMatch=5 / strategy=lazy2, repStartValue {1, 4, 8}.
    const FIXTURE: &str = include_str!("../../../tests/data/lazy2/lazy2-w17.txt");

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn lazy2_matches_c_reference_fixture() {
        let params = CParams {
            window_log: NonZeroU8::new(17).unwrap(),
            chain_log: NonZeroU8::new(15).unwrap(),
            hash_log: NonZeroU8::new(16).unwrap(),
            search_log: NonZeroU8::new(2).unwrap(),
            min_match: NonZeroU8::new(5).unwrap(),
            target_length: 0,
            strategy: crate::parameters::Strategy::Lazy2,
        };
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

        let parsed = parse_fixture(FIXTURE);

        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        lazy2_sequences(
            &data,
            &params,
            &mut hash_table,
            &mut chain_table,
            &mut literals,
            &mut sequences,
        )
        .expect("lazy2 should succeed");

        assert_seqs_match(&sequences, &parsed.expected_seqs);

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    #[test]
    fn lazy2_tiny_block_returns_literals_only() {
        let params = CParams {
            window_log: NonZeroU8::new(17).unwrap(),
            chain_log: NonZeroU8::new(15).unwrap(),
            hash_log: NonZeroU8::new(16).unwrap(),
            search_log: NonZeroU8::new(2).unwrap(),
            min_match: NonZeroU8::new(5).unwrap(),
            target_length: 0,
            strategy: crate::parameters::Strategy::Lazy2,
        };
        let data = b"abcdefghij";
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        lazy2_sequences(
            data,
            &params,
            &mut hash_table,
            &mut chain_table,
            &mut literals,
            &mut sequences,
        )
        .expect("lazy2 should succeed");
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences, []);
    }
}
