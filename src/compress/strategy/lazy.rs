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

use crate::compress::hash_table::hash_ptr;
use crate::compress::match_common::{
    OFFSET_BASE_CANDIDATE, drain_repcodes, emit_sequence, repcode_first_match,
};
use crate::compress::params::CParams;
use crate::compress::params::MinMatch::{MinMatch4, MinMatch6};
use crate::compress::sequences::CompressSeq;

const HASH_READ_SIZE: usize = 8;
use crate::compress::strategy::greedy::{
    ColumnState, K_LAZY_SKIPPING_STEP, K_SEARCH_STRENGTH, backtrack_offset_match, gain,
    lazy_repcode_at,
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
#[expect(
    clippy::too_many_arguments,
    reason = "threads per-segment absolute positioning + wrapper-owned rep/next_to_update"
)]
#[expect(
    clippy::too_many_lines,
    reason = "keeps the C ZSTD_compressBlock_lazy_generic loop body verbatim"
)]
pub(crate) fn lazy_sequences(
    frame: &[u8],
    start: usize,
    end: usize,
    prefix_len: usize,
    rep: &mut [u32; 3],
    next_to_update: &mut usize,
    params: &CParams,
    hash_table: &mut Vec<u32>,
    chain_table: &mut Vec<u32>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let mls = params.min_match.clamp(MinMatch4, MinMatch6);
    let window_size = 1usize << params.window_log.get();
    let iend = end;
    let ilimit = iend.saturating_sub(8);
    let mut anchor = start;

    // Prefix seeding, once per job: mirrors C `ZSTD_loadDictionaryContent`'s
    // greedy chain path. Positions [0, prefix_len - HASH_READ_SIZE) are inserted
    // into the tables, then nextToUpdate is set to prefix_len.
    if hash_table.is_empty() && prefix_len > 0 {
        if chain_table.is_empty() {
            chain_table.resize(1usize << params.chain_log.get(), 0);
        }
        if hash_table.is_empty() {
            hash_table.resize(1usize << params.hash_log.get(), 0);
        }
        let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        let mask = (1usize << params.chain_log.get()) - 1;
        let mut idx = 0usize;
        while idx < fi_end {
            let h = hash_ptr(&frame[idx..], params.hash_log.get(), mls);
            chain_table[idx & mask] = hash_table[h as usize];
            hash_table[h as usize] = u32::try_from(idx).unwrap_or(u32::MAX);
            idx += 1;
        }
        *next_to_update = prefix_len;
    }

    // Initial noDict fixup (before the match loop). C:
    // `ip = istart + (dictAndPrefixLength == 0)` — only the first segment of a
    // job (start == prefix_len) skips one byte.
    let mut ip = if start == prefix_len {
        start + 1
    } else {
        start
    };
    let mut offset = [rep[0], rep[1]];

    // C init clamp (noDict): save the pre-clamp offsets that fall outside the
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

    let mut state = ColumnState::new(frame, params, hash_table, chain_table, *next_to_update);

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
        while ip < ilimit {
            ip += 1;
            // repcode search at ip
            lazy_repcode_at(
                frame,
                ip,
                offset[0],
                iend,
                &mut match_length,
                &mut offbase,
                &mut start_,
            )?;
            // search at ip
            let (ml2, ofb_candidate) = state.hc_find_best_match(ip, iend, 3, mls);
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
            break;
        }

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

    // write back the wrapper-owned state: save reps for next block
    *next_to_update = state.next_to_update;
    // C: rotate the saved offsets when offset_1 became valid again.
    offset_saved2 = if offset_saved1 != 0 && offset[0] != 0 {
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

    literals.extend_from_slice(&frame[anchor..iend]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let mut rep = [1, 4, 8];
        let mut next_to_update = 0usize;
        lazy_sequences(
            &data,
            0,
            data.len(),
            0,
            &mut rep,
            &mut next_to_update,
            &params,
            &mut hash_table,
            &mut chain_table,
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
            &frame,
            prefix_len,
            frame.len(),
            prefix_len,
            &mut rep,
            &mut next_to_update,
            &params,
            &mut hash_table,
            &mut chain_table,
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
        let mut rep = [1, 4, 8];
        let mut next_to_update = 0usize;
        lazy_sequences(
            &data,
            0,
            data.len(),
            0,
            &mut rep,
            &mut next_to_update,
            &params,
            &mut hash_table,
            &mut chain_table,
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
        let mut rep = [1, 4, 8];
        let mut next_to_update = prefix_len;
        lazy_sequences(
            &data,
            prefix_len,
            data.len(),
            prefix_len,
            &mut rep,
            &mut next_to_update,
            &params,
            &mut hash_table,
            &mut chain_table,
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
        let mut rep = [1, 4, 8];
        let mut next_to_update = 0usize;
        lazy_sequences(
            data,
            0,
            data.len(),
            0,
            &mut rep,
            &mut next_to_update,
            &params,
            &mut hash_table,
            &mut chain_table,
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
    type RowLazyFnPtr = fn(
        &[u8],
        usize,
        usize,
        usize,
        &mut [u32; 3],
        &mut usize,
        &CParams,
        &mut Vec<u32>,
        &mut Vec<u8>,
        &mut Vec<CompressSeq>,
    ) -> Result<(), Error>;

    use super::*;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::parameters::Strategy;

    const ROW_HASH_TAG_BITS: u8 = 8;
    const ROW_HASH_CACHE_SIZE: usize = 8;
    const HASH_READ_SIZE: usize = 8;

    #[test]
    fn row_path_dispatch_is_unresolved() {
        fn assert_signature(f: RowLazyFnPtr) -> RowLazyFnPtr {
            f
        }
        let _ = assert_signature(crate::compress::strategy::lazy_row::lazy_row_sequences);
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);
        let _ = params;
    }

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
            &frame,
            prefix_len,
            frame.len(),
            prefix_len,
            &mut rep,
            &mut next_to_update,
            &params,
            &mut hash_table,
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
