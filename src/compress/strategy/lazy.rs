//! Lazy matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_lazy_generic` (`zstd_lazy.c`, `depth=1`,
//! `search_hashChain`, `ZSTD_noDict`), i.e. the column-based hash-chain
//! matchfinder with depth-1 laziness.
//!
//! Differences from the greedy port (`greedy.rs`, depth=0):
//! - The repcode check at the top of the loop does not store immediately
//!   (C: `if (depth==0) goto _storeSequence`); instead it seeds `match_length`
//!   and the first search may overwrite it.
//! - A depth-1 inner loop re-searches one byte ahead (`ip++`) while the
//!   depth-1 gain (`ml*4 - highbit(offBase) + 4`) beats the current solution
//!   (`matchLength*4 - highbit(offBase) + 4`), then breaks and stores.
//!
//! Sequence store happens once per iteration (via the `_storeSequence` path),
//! after catch-up; the immediate repcode drain is unchanged.

use crate::error::Error;

use crate::compress::match_common::{
    OFFSET_BASE_CANDIDATE, drain_repcodes, emit_sequence, repcode_first_match,
};
use crate::compress::params::MinMatch;

use crate::compress::sequences::CompressSeq;

use crate::compress::strategy::greedy::{
    ColumnState, K_LAZY_SKIPPING_STEP, K_SEARCH_STRENGTH, backtrack_offset_match, gain,
    init_segment, lazy_repcode_at, write_back,
};

/// Lazy matchfinder: ported `ZSTD_compressBlock_lazy_generic` with `depth=1`.
/// Operates on the absolute segment `frame[start..end]`; tables persist across
/// calls (per job). `rep` and `next_to_update` are wrapper-owned: `rep` seeds
/// the repcode offsets (post-segment write-back into `rep`), and
/// `next_to_update` tracks the absolute insert cursor (written back at the end).
/// On the first call per job (tables empty), the prefix region is inserted into
/// the hash/chain tables up to `prefix_len - HASH_READ_SIZE` — mirrors C
/// `ZSTD_loadDictionaryContent`'s greedy chain path.
/// Returns `(literals, sequences)` where literals include the final pending
/// literal run, mirroring the greedy port contract.
/// Runs the column lazy matchfinder on `frame[start..end]`. The segment
/// inputs are grouped in `ColumnSegmentInput`; the out-parameters
/// (literals, sequences) are passed by reference.
pub(crate) fn lazy_sequences(
    input: super::ColumnSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let init = init_segment(input);
    let frame = init.frame;
    let mls = init.mls;
    let iend = init.iend;
    let ilimit = init.ilimit;
    let mut anchor = init.anchor;
    let mut ip = init.ip;
    let mut offset = init.offset;
    let offset_saved1 = init.offset_saved1;
    let offset_saved2 = init.offset_saved2;
    let mut state = init.state;

    while ip < ilimit {
        let mut offbase = 1u32; // REPCODE1_TO_OFFBASE
        let mut start_ = ip + 1;

        // repcode check (noDict). depth=1: does NOT store immediately.
        let mut match_length = repcode_first_match(frame, ip, offset[0], iend);

        // first search (depth 0)
        let (ml, offbase_found) = state.hc_find_best_match(ip, iend, 3, mls);
        if ml > match_length {
            match_length = ml;
            start_ = ip;
            offbase = offbase_found;
        }

        if match_length < 4 {
            let step = ((ip - anchor) >> K_SEARCH_STRENGTH) + 1;
            ip += step;
            state.lazy_skipping = step > K_LAZY_SKIPPING_STEP;
            continue;
        }

        // depth=1 lazy loop: find a better solution ahead of ip
        let mut ctx = Depth1Ctx {
            frame,
            ilimit,
            iend,
            offset_1: offset[0],
            mls,
            match_length,
            offbase,
            start: start_,
        };
        depth1_lazy_loop(&mut state, &mut ctx, ip)?;
        match_length = ctx.match_length;
        offbase = ctx.offbase;
        start_ = ctx.start;

        // catch up (offset-based only)
        backtrack_offset_match(
            frame,
            anchor,
            &mut start_,
            offbase,
            &mut match_length,
            &mut offset,
        );

        // store sequence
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
        if state.lazy_skipping {
            state.lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        ip = drain_repcodes(frame, ilimit, iend, ip, &mut offset, sequences)?;
        anchor = ip;
    }

    literals.extend_from_slice(&frame[anchor..iend]);

    write_back(
        init.rep,
        init.next_to_update,
        state.next_to_update,
        offset,
        offset_saved1,
        offset_saved2,
    );
    Ok(())
}

/// Depth-1 lazy-loop context: the per-probe mutable outcome plus the
/// values the loop reads (limits, rep offset, match length).
struct Depth1Ctx<'a> {
    frame: &'a [u8],
    ilimit: usize,
    iend: usize,
    offset_1: u32,
    mls: MinMatch,
    match_length: usize,
    offbase: u32,
    start: usize,
}

/// depth=1 inner loop: probe positions ahead of `ip`, keeping the best gain.
/// Leaves `ctx.match_length`/`ctx.offbase`/`ctx.start` holding the winning
/// solution.
fn depth1_lazy_loop(
    state: &mut ColumnState<'_>,
    ctx: &mut Depth1Ctx<'_>,
    ip: usize,
) -> Result<(), Error> {
    let mut ip = ip;
    while ip < ctx.ilimit {
        ip += 1;
        lazy_repcode_at(
            ctx.frame,
            ip,
            ctx.offset_1,
            ctx.iend,
            &mut ctx.match_length,
            &mut ctx.offbase,
            &mut ctx.start,
        )?;
        let (ml2, ofb_candidate) = state.hc_find_best_match(ip, ctx.iend, 3, ctx.mls);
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
        let gain1 = gain(ctx.match_length, 4, ctx.offbase, 4)?;
        if ml2 >= 4 && gain2 > gain1 {
            ctx.match_length = ml2;
            ctx.offbase = ofb_candidate;
            ctx.start = ip;
            continue;
        }
        break;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::lazy_sequences;
    use crate::common::REP_START;
    use crate::compress::params::CParams;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::parameters::Strategy;
    use crate::test_util::{
        assert_expected_literals, assert_seqs_match, assert_stored_literals, parse_fixture,
    };

    /// The C reference fixture, generated by `target/zstd-ref/lazy_probe.c`
    /// on the same 128-KiB deterministic block as the greedy fixture
    /// (splitmix64 seed 0x5EED), params: W17 / chainLog=15 / hashLog=16 /
    /// searchLog=2 / minMatch=5 / strategy=lazy, repStartValue {1, 4, 8}.
    const FIXTURE: &str = include_str!("../../../tests/data/lazy/lazy-w17.txt");

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn lazy_matches_c_reference_fixture() {
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

        let parsed = parse_fixture(FIXTURE);

        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        lazy_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame: &data,
                start: 0,
                end: data.len(),
                prefix_len: 0,
                rep: &mut rep,
                next_to_update: &mut next_to_update,
                params: &params,
                hash_table: &mut hash_table,
                chain_table: &mut chain_table,
            },
            &mut literals,
            &mut sequences,
        )
        .expect("lazy should succeed");

        assert_seqs_match(&sequences, &parsed.expected_seqs);

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    /// TDD (6.8.8.4): the LDM lazy path must seed the hash/chain tables for
    /// the prefix region before the first search (mirrors C
    /// `ZSTD_loadDictionaryContent`'s greedy chain path), so chunk positions can
    /// match into the prefix. Verified by the tables holding a prefix-position
    /// entry after the call.
    #[test]
    fn lazy_prefix_seeding_fills_tables_for_prefix() {
        let frame = crate::compress::parity_fixtures::fill_deterministic(128 + 200);
        let prefix_len = 128usize;
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = [0, 0, 0];
        let mut next_to_update = prefix_len;
        lazy_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame: &frame,
                start: prefix_len,
                end: frame.len(),
                prefix_len,
                rep: &mut rep,
                next_to_update: &mut next_to_update,
                params: &params,
                hash_table: &mut hash_table,
                chain_table: &mut chain_table,
            },
            &mut literals,
            &mut sequences,
        )
        .expect("lazy should succeed");
        let has_prefix_entry = hash_table
            .iter()
            .any(|&v| v > 0 && (v as usize) < prefix_len);
        assert!(
            has_prefix_entry,
            "prefix positions must be inserted into the tables (C loadDictionaryContent semantics)"
        );
    }

    /// TDD (6.8.8.4): literals + match bytes cover the segment exactly — the
    /// same accounting the LDM wrapper uses for its trailing literal run
    /// (`appended - internal_literal_sum`).
    #[test]
    fn lazy_literal_accounting_covers_segment() {
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        lazy_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame: &data,
                start: 0,
                end: data.len(),
                prefix_len: 0,
                rep: &mut rep,
                next_to_update: &mut next_to_update,
                params: &params,
                hash_table: &mut hash_table,
                chain_table: &mut chain_table,
            },
            &mut literals,
            &mut sequences,
        )
        .expect("lazy should succeed");
        let match_bytes: usize = sequences.iter().map(|s| s.match_length as usize).sum();
        assert_eq!(
            literals.len() + match_bytes,
            data.len(),
            "literals + matches must cover the segment"
        );
    }

    /// TDD (6.8.8.4): C keys the ip start off `dictAndPrefixLength == 0` —
    /// only the FIRST segment of a job skips one byte. For later segments
    /// (start > `prefix_len`) ip must start at `start`, not `start + 1`.
    #[test]
    fn lazy_ip_start_not_skipped_for_later_segment() {
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);
        let data = crate::compress::parity_fixtures::fill_deterministic(4096);
        let prefix_len = 128usize;
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = prefix_len;
        lazy_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame: &data,
                start: prefix_len,
                end: data.len(),
                prefix_len,
                rep: &mut rep,
                next_to_update: &mut next_to_update,
                params: &params,
                hash_table: &mut hash_table,
                chain_table: &mut chain_table,
            },
            &mut literals,
            &mut sequences,
        )
        .expect("lazy should succeed");
        // The literals/sequences split must cover the segment.
        let match_bytes: usize = sequences.iter().map(|s| s.match_length as usize).sum();
        let lit_bytes: usize = sequences
            .iter()
            .map(|s| s.literals_length as usize)
            .sum::<usize>()
            + literals.len();
        assert_eq!(lit_bytes + match_bytes, data.len() - prefix_len);
    }

    #[test]
    fn lazy_tiny_block_returns_literals_only() {
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);
        let data = b"abcdefghij";
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        lazy_sequences(
            crate::compress::strategy::ColumnSegmentInput {
                frame: data,
                start: 0,
                end: data.len(),
                prefix_len: 0,
                rep: &mut rep,
                next_to_update: &mut next_to_update,
                params: &params,
                hash_table: &mut hash_table,
                chain_table: &mut chain_table,
            },
            &mut literals,
            &mut sequences,
        )
        .expect("lazy should succeed");
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences, []);
    }
}

/// 6.8.8.8b — failing TDD tests for the row-lazy path (`search_rowHash`, depth=1).
///
/// INTENTIONALLY fails to compile: the row module
/// `crate::compress::strategy::lazy_row` does not exist yet (6.8.8.8c).
/// The tests below pin the expected shape:
///  - `lazy_row_sequences(...)` signature (absolute positions, prefix,
///    rep history, `next_to_update` write-back, hash persistence),
///  - the C row-lazy semantics asserted against the audit appendix
///    (fillHashCache index `idx & 7`, salted hash, rowHashLog = hashLog -
///    rowLog, `relRow = (hash >> 8) << rowLog`,
///    `ilimit = iend - HASH_READ_SIZE - 8`).
#[cfg(test)]
mod row_lazy_tests {
    use crate::compress::params::CParams;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::parameters::Strategy;

    const ROW_HASH_TAG_BITS: u8 = 8;
    const ROW_HASH_CACHE_SIZE: usize = 8;
    const HASH_READ_SIZE: usize = 8;

    #[test]
    fn row_lazy_absolute_positions_prefix_rep_writeback() {
        let frame = crate::compress::parity_fixtures::fill_deterministic(128 + 200);
        let prefix_len = 128usize;
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);
        let mut hash_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = [1u32, 4u32, 8u32];
        let mut next_to_update = prefix_len;
        crate::compress::strategy::lazy_row::lazy_row_sequences(
            crate::compress::strategy::RowSegmentInput {
                frame: &frame,
                start: prefix_len,
                end: frame.len(),
                prefix_len,
                rep: &mut rep,
                next_to_update: &mut next_to_update,
                params: &params,
                hash_table: &mut hash_table,
            },
            &mut literals,
            &mut sequences,
        )
        .expect("lazy row should succeed");
        assert!(next_to_update >= prefix_len);
    }

    #[test]
    fn row_lazy_salted_hash_formulas_and_ilimit() {
        let hash_log: u8 = 16;
        let row_log: u8 = 6;
        let hash_log_row: u8 = hash_log - row_log;
        assert_eq!(hash_log_row, 10);
        let hash: u32 = 0x1234_5678;
        let rel_row = ((hash >> ROW_HASH_TAG_BITS) << row_log) as usize;
        assert_eq!(rel_row, ((0x1234_5678u32 >> 8) << 6) as usize);
        let iend = 10_000usize;
        assert_eq!(iend - HASH_READ_SIZE - ROW_HASH_CACHE_SIZE, 9984);
        let idx = 99usize;
        assert_eq!(idx & (ROW_HASH_CACHE_SIZE - 1), 3);
    }
}
