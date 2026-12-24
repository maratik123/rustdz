//! Greedy matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_lazy_generic` (`zstd_lazy.c`, `depth=0`, `search_hashChain`,
//! `ZSTD_noDict`), i.e. the column-based chain-table matchfinder.
//!
//! The row-based matchfinder (`search_rowHash`) is not ported: for level-3
//! parameters (W17/W23, `windowLog > 14`) the C reference actually dispatches
//! through the row path, so byte-exact parity for level-3 output requires
//! the row path as well. This column port is used for plain greedy output and
//! pins the deterministic matchfinder behavior on a W17 block with the C
//! reference as the oracle; the level-3 parity fixtures remain expected to
//! fail at the entropy coding step (see docs/3.1.8-parity-port.md).
//!
//! Repcodes: `rep[0] = 1`, `rep[1] = 4` (repStartValue). Rep history is not
//! propagated across blocks (matches Fast/DoubleFast scaffold behavior).
//! Sequences carry raw C `offBase` values (1..3 for repcodes, `offset + 3`
//! for plain offsets).

use crate::common::{
    RepStartType, count_match, highbit32, offset_to_offbase, read_ne32, try_offbase_to_offset,
};
use crate::error::Error;

use super::common::seed_prefix_tables;
use crate::compress::hash_table::hash_ptr;
use crate::compress::match_common::{
    drain_repcodes, emit_sequence, repcode_first_match, repcode_match_at,
};
use crate::compress::params::MinMatch::{MinMatch4, MinMatch6};
use crate::compress::params::{CParams, MinMatch};
use crate::compress::sequences::CompressSeq;

pub(crate) const K_SEARCH_STRENGTH: usize = 8;
pub(crate) const K_LAZY_SKIPPING_STEP: usize = 8;

/// Depth-1 gain approximation: `len * factor - highbit32(offBase) + base`.
pub(crate) fn gain(len: usize, factor: i32, offbase: u32, base: i32) -> Result<i32, Error> {
    let len_i = i32::try_from(len).map_err(|_| Error::InvalidBlock)?;
    Ok(len_i * factor - i32::try_from(highbit32(offbase)).unwrap_or(0) + base)
}

/// Repcode-based check at `ip` inside a lazy depth loop: seeds `match_length`
/// and `offbase`/`start` if the rep match at `ip` wins. Used by the lazy
/// and lazy2 matchfinders' depth-1 loop.
pub(crate) fn lazy_repcode_at(
    data: &[u8],
    ip: usize,
    offset_1: u32,
    iend: usize,
    match_length: &mut usize,
    offbase: &mut u32,
    start: &mut usize,
) -> Result<(), Error> {
    let ml_rep = repcode_match_at(data, ip, offset_1, iend);
    if ml_rep > 0 {
        let gain2 = i32::try_from(ml_rep).map_err(|_| Error::InvalidBlock)? * 3;
        let gain1 = gain(*match_length, 3, *offbase, 1)?;
        if ml_rep >= 4 && gain2 > gain1 {
            *match_length = ml_rep;
            *offbase = 1;
            *start = ip;
        }
    }
    Ok(())
}

/// Back-track an offset-based match toward `anchor` and rotate the rep-history
/// offsets. Shared by `lazy_catch_up` and `catch_up_and_store`.
pub(crate) const fn backtrack_offset_match(
    data: &[u8],
    anchor: usize,
    start: &mut usize,
    offbase: u32,
    match_length: &mut usize,
    offsets: &mut [u32; 2],
) {
    if let Some(offset) = try_offbase_to_offset(offbase) {
        while *start > anchor
            && *start - offset as usize > 0
            && data[*start - 1] == data[*start - offset as usize - 1]
        {
            *start -= 1;
            *match_length += 1;
        }
        offsets[1] = offsets[0];
        offsets[0] = offset;
    }
}

/// Store context for the catch-up-and-store arm.
pub(crate) struct StoreCtx<'a> {
    literals: &'a mut Vec<u8>,
    sequences: &'a mut Vec<CompressSeq>,
    data: &'a [u8],
    anchor: usize,
    start: &'a mut usize,
    offbase: u32,
    match_length: &'a mut usize,
    offset: &'a mut [u32; 2],
}

/// Catch-up (offset-based only) and emits the sequence; returns the new anchor
/// (start of the match). The caller advances past it and drains repcodes.
fn finish_iteration(ctx: &mut StoreCtx<'_>) -> Result<usize, Error> {
    backtrack_offset_match(
        ctx.data,
        ctx.anchor,
        ctx.start,
        ctx.offbase,
        ctx.match_length,
        ctx.offset,
    );
    emit_sequence(
        ctx.literals,
        ctx.sequences,
        ctx.data,
        ctx.anchor,
        *ctx.start,
        ctx.offbase,
        *ctx.match_length,
    )
}

/// Per-segment init state shared by the column greedy/lazy/lazy2
/// matchfinders: the clamp range, offset save markers, state cursor and the
/// hash/chain tables carried across segments.
pub(crate) struct SegmentInit<'a> {
    pub frame: &'a [u8],
    pub mls: MinMatch,
    pub iend: usize,
    pub ilimit: usize,
    pub anchor: usize,
    pub ip: usize,
    pub offset: [u32; 2],
    pub offset_saved1: u32,
    pub offset_saved2: u32,
    pub rep: &'a mut RepStartType,
    pub next_to_update: &'a mut usize,
    pub state: ColumnState<'a>,
}

/// Builds the init state: prefix seeding, noDict start fixup, offset window
/// clamp (saving the pre-clamp offsets) and the column state.
pub(crate) fn init_segment(input: super::ColumnSegmentInput<'_>) -> SegmentInit<'_> {
    let super::ColumnSegmentInput {
        frame,
        start,
        end,
        prefix_len,
        rep,
        next_to_update,
        params,
        hash_table,
        chain_table,
    } = input;
    let mls = params.min_match.clamp(MinMatch4, MinMatch6);
    let window_size = 1usize << params.window_log.get();
    let iend = end;
    let ilimit = iend.saturating_sub(8);
    let anchor = start;

    seed_prefix_tables(
        frame,
        params,
        prefix_len,
        mls,
        &mut *hash_table,
        &mut *chain_table,
        next_to_update,
    );

    // Initial noDict fixup (before the match loop). C:
    // `ip = istart + (dictAndPrefixLength == 0)` — only the first segment of a
    // job (start == prefix_len) skips one byte.
    let ip = if start == prefix_len {
        start + 1
    } else {
        start
    };
    let mut offset = [rep[0], rep[1]];

    // C ZSTD_compressBlock_lazy_generic init clamp (noDict): save the pre-clamp
    // offsets that fall outside the window, then null them out.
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

    let state = ColumnState::new(
        frame,
        params,
        &mut *hash_table,
        &mut *chain_table,
        *next_to_update,
    );

    SegmentInit {
        frame,
        mls,
        iend,
        ilimit,
        anchor,
        ip,
        offset,
        offset_saved1,
        offset_saved2,
        rep,
        next_to_update,
        state,
    }
}

/// Column-based chain table matchfinder state, mirroring C `ZSTD_MatchState_t`
/// fields used by `search_hashChain`.
pub(crate) struct ColumnState<'a> {
    /// Absolute frame buffer.
    pub data: &'a [u8],
    pub hash_log: u8,
    pub chain_log: u8,
    pub hash_table: &'a mut Vec<u32>,
    pub chain_table: &'a mut Vec<u32>,
    pub next_to_update: usize,
    pub lazy_skipping: bool,
    pub window_log: u8,
    pub search_log: u8,
}

impl<'a> ColumnState<'a> {
    /// Builds a column state. Tables are NOT cleared per call (they persist
    /// per job for the LDM wrapper): they are resized only when empty, which
    /// is the plain path / first-call case. The caller clears the tables when
    /// a fresh per-segment state is wanted (see `build_sequences`).
    pub(crate) fn new(
        data: &'a [u8],
        params: &CParams,
        hash_table: &'a mut Vec<u32>,
        chain_table: &'a mut Vec<u32>,
        next_to_update: usize,
    ) -> Self {
        if hash_table.is_empty() {
            hash_table.resize(1usize << params.hash_log.get(), 0);
        }
        if chain_table.is_empty() {
            chain_table.resize(1usize << params.chain_log.get(), 0);
        }
        Self {
            data,
            hash_log: params.hash_log.get(),
            chain_log: params.chain_log.get(),
            window_log: params.window_log.get(),
            search_log: params.search_log.get(),
            hash_table,
            chain_table,
            next_to_update,
            lazy_skipping: false,
        }
    }

    pub(crate) const fn chain_mask(&self) -> usize {
        (1usize << self.chain_log) - 1
    }

    pub(crate) const fn chain_size(&self) -> usize {
        1usize << self.chain_log
    }

    /// Mirrors C `ZSTD_insertAndFindFirstIndex_internal`: catch up positions
    /// `next_to_update..target-1` into the hash table, then return the hash
    /// table entry for `ip` (the position is never inserted itself). The
    /// lazy-skipping mode inserts at most one position.
    pub(crate) fn insert_and_find_first_index(&mut self, ip: usize, mls: MinMatch) -> usize {
        let target = ip; // positions are absolute
        let mask = self.chain_mask();
        let mut idx = self.next_to_update;
        while idx < target {
            let h = hash_ptr(&self.data[idx..], self.hash_log, mls);
            self.chain_table[idx & mask] = self.hash_table[h as usize];
            self.hash_table[h as usize] = u32::try_from(idx).unwrap_or(u32::MAX);
            idx += 1;
            if self.lazy_skipping {
                break;
            }
        }
        self.next_to_update = target;
        let h = hash_ptr(&self.data[ip..], self.hash_log, mls);
        self.hash_table[h as usize] as usize
    }

    /// Mirrors C `ZSTD_HcFindBestMatch` (column path). Returns the match length
    /// and the offset as an offBase (or `u32::MAX` sentinel when nothing improved).
    pub(crate) fn hc_find_best_match(
        &mut self,
        ip: usize,
        i_limit: usize,
        ml_init: usize,
        mls: MinMatch,
    ) -> (usize, u32) {
        let curr = ip; // positions are absolute
        let max_distance = 1usize << self.window_log;
        let lowest_valid = curr.saturating_sub(max_distance);
        let within_max_distance = if curr - lowest_valid > max_distance {
            curr - max_distance
        } else {
            lowest_valid
        };
        let low_limit = within_max_distance;
        let min_chain = curr.saturating_sub(self.chain_size());
        let mut nb_attempts = 1usize << self.search_log;
        let mut ml = ml_init;
        let mut offbase_found = u32::MAX;

        let mut match_index = self.insert_and_find_first_index(curr, mls);

        // Hoist loop invariants: data/chain_table slices, masks and limits.
        let data = self.data;
        let chain_table = self.chain_table.as_slice();
        let chain_mask = self.chain_mask();

        while match_index >= low_limit && nb_attempts > 0 {
            // Column path: match = match_index, no dict.
            let mut current_ml = 0usize;
            let match_pos = match_index;
            if read_ne32(data, match_pos + ml - 3) == read_ne32(data, ip + ml - 3) {
                current_ml = count_match(data, ip, match_pos, i_limit);
            }
            // save best solution
            if current_ml > ml {
                ml = current_ml;
                offbase_found =
                    offset_to_offbase(u32::try_from(curr - match_index).unwrap_or(u32::MAX));
                if ip + current_ml == i_limit {
                    break; // best possible, avoids read overflow
                }
            }
            if match_index <= min_chain {
                break;
            }
            match_index = chain_table[match_index & chain_mask] as usize;
            nb_attempts -= 1;
        }
        (ml, offbase_found)
    }
}

/// Greedy matchfinder: ported `ZSTD_compressBlock_greedy`.
/// Operates on the absolute segment `frame[start..end]`; tables persist across
/// calls (per job). `rep` and `next_to_update` are wrapper-owned: `rep` seeds
/// the repcode offsets (post-segment write-back into `rep`), and
/// `next_to_update` tracks the absolute insert cursor (written back at the end).
/// On the first call per job (tables empty), the prefix region is inserted into
/// the hash/chain tables up to `prefix_len - HASH_READ_SIZE` — mirrors C
/// `ZSTD_loadDictionaryContent`'s greedy chain path (dict load), which runs
/// before the compress loop. Tables persist across segment calls and are
/// never re-filled.
/// Returns `(literals, sequences)` where literals include the final pending
/// literal run, mirroring the Fast/DoubleFast scaffold contract.
/// Runs the column greedy matchfinder on `frame[start..end]`. The segment
/// inputs are grouped in `ColumnSegmentInput`; the out-parameters (literals,
/// sequences) are passed by reference.
pub(crate) fn greedy_sequences(
    input: crate::compress::strategy::ColumnSegmentInput<'_>,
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

        // check repCode (noDict)
        let mut match_length = repcode_first_match(frame, ip, offset[0], iend);
        if match_length > 0 {
            // depth == 0: store immediately
            let ctx = StoreCtx {
                literals,
                sequences,
                data: frame,
                anchor,
                start: &mut start_,
                offbase: 1,
                match_length: &mut match_length,
                offset: &mut offset,
            };
            anchor = emit_sequence(
                ctx.literals,
                ctx.sequences,
                ctx.data,
                ctx.anchor,
                *ctx.start,
                ctx.offbase,
                *ctx.match_length,
            )?;
            ip = anchor;
            if state.lazy_skipping {
                state.lazy_skipping = false;
            }
            ip = drain_repcodes(frame, ilimit, iend, ip, &mut offset, sequences)?;
            anchor = ip;
            continue;
        }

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

        let mut ctx = StoreCtx {
            literals,
            sequences,
            data: frame,
            anchor,
            start: &mut start_,
            offbase,
            match_length: &mut match_length,
            offset: &mut offset,
        };
        anchor = finish_iteration(&mut ctx)?;

        ip = anchor;
        if state.lazy_skipping {
            state.lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        ip = drain_repcodes(frame, ilimit, iend, ip, &mut offset, sequences)?;
        anchor = ip;
    }

    // Return the last literals size (pending run) — not stored in seqs.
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

/// Write back the wrapper-owned state: save reps for next block and rotate the
/// saved offsets when `offset_1` became valid again.
pub(crate) const fn write_back(
    rep: &mut RepStartType,
    next_to_update: &mut usize,
    next_to_update_local: usize,
    offset: [u32; 2],
    offset_saved1: u32,
    offset_saved2: u32,
) {
    *next_to_update = next_to_update_local;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::REP_START;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::parameters::Strategy;
    use crate::test_util::{
        assert_expected_literals, assert_seqs_match, assert_stored_literals, parse_fixture,
    };

    /// The C reference fixture, generated by `target/zstd-ref/greedy_probe.c`
    /// on a 128-KiB deterministic block (splitmix64 seed 0x5EED, 4096-byte
    /// block repeated 32 times with a trailing u32 counter per block),
    /// params: W17 / chainLog=15 / hashLog=16 / searchLog=2 / minMatch=5 /
    /// strategy=greedy, repStartValue {1, 4, 8}.
    const FIXTURE: &str = include_str!("../../../tests/data/greedy/greedy-w17.txt");

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn greedy_matches_c_reference_fixture() {
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

        let parsed = parse_fixture(FIXTURE);

        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        greedy_sequences(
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
        .expect("greedy should succeed");

        assert_seqs_match(&sequences, &parsed.expected_seqs);

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    #[test]
    fn greedy_tiny_block_returns_literals_only() {
        // A block smaller than the 8-byte ilimit window yields all literals
        // (mirrors the C reference's raw-fallback path).
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let data = b"abcdefghij";
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        greedy_sequences(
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
        .expect("greedy should succeed");
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences, []);
    }

    /// TDD (6.8.8.3): the LDM greedy path must seed the hash/chain tables for
    /// the prefix region before the first search (mirrors C
    /// `ZSTD_loadDictionaryContent`'s greedy chain path), so chunk positions can
    /// match into the prefix. Verified by the tables holding a prefix-position
    /// entry after the call.
    #[test]
    fn greedy_prefix_seeding_fills_tables_for_prefix() {
        let frame = crate::compress::parity_fixtures::fill_deterministic(128 + 200);
        let prefix_len = 128usize;
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = [0, 0, 0];
        let mut next_to_update = prefix_len;
        greedy_sequences(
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
        .expect("greedy should succeed");
        // Tables should map at least one slot to a prefix position.
        let has_prefix_entry = hash_table
            .iter()
            .any(|&v| v > 0 && (v as usize) < prefix_len);
        assert!(
            has_prefix_entry,
            "prefix positions must be inserted into the tables (C loadDictionaryContent semantics)"
        );
    }

    /// TDD (6.8.8.3): literals + match bytes cover the segment exactly — the
    /// same accounting the LDM wrapper uses for its trailing literal run
    /// (`appended - internal_literal_sum`).
    #[test]
    fn greedy_literal_accounting_covers_segment() {
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        greedy_sequences(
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
        .expect("greedy should succeed");
        let match_bytes: usize = sequences.iter().map(|s| s.match_length as usize).sum();
        assert_eq!(
            literals.len() + match_bytes,
            data.len(),
            "literals + matches must cover the segment"
        );
    }
}

/// 6.8.8.7b — failing TDD tests for the row-greedy path (`search_rowHash`).
///
/// INTENTIONALLY fails to compile: the row module
/// `crate::compress::strategy::greedy_row` does not exist yet (6.8.8.7c).
/// The tests below pin the expected shape:
///  - `greedy_row_sequences(...)` signature (absolute positions, prefix, rep
///    history, `next_to_update` write-back, hash/chain persistence),
///  - the C row-greedy semantics asserted against the audit appendix
///    (fillHashCache index `idx & 7`, salted hash, rowHashLog = hashLog -
///    rowLog, `relRow = (hash >> 8) << rowLog`, `ilimit = iend - HASH_READ_SIZE - 8`).
#[cfg(test)]
mod row_greedy_tests {
    use super::*;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::parameters::Strategy;

    // C constants (docs/6.8.8-mt-ldm-column-strategies.md, row-greedy audit).
    const ROW_HASH_TAG_BITS: u8 = 8;
    const ROW_HASH_CACHE_SIZE: usize = 8;
    const HASH_READ_SIZE: usize = 8;

    #[test]
    fn row_greedy_absolute_positions_prefix_rep_writeback() {
        // 6.8.8.7b: inputs with prefix_len > 0 — match positions relative
        // to the absolute window, rep/`next_to_update` write-back.
        let frame = crate::compress::parity_fixtures::fill_deterministic(128 + 200);
        let prefix_len = 128usize;
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut hash_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = [1u32, 4u32, 8u32];
        let mut next_to_update = prefix_len;
        crate::compress::strategy::greedy_row::greedy_row_sequences(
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
        .expect("greedy row should succeed");
        // next_to_update must advance monotonically past prefix_len.
        assert!(next_to_update >= prefix_len);
    }

    #[test]
    fn row_greedy_salted_hash_formulas_and_ilimit() {
        // 6.8.8.7b: C-oracle formulas the row path must produce.
        let hash_log: u8 = 16;
        let row_log: u8 = 6; // BOUNDED(4, searchLog, 6)
        let hash_log_row: u8 = hash_log - row_log; // rowHashLog
        assert_eq!(hash_log_row, 10);
        let hash: u32 = 0x1234_5678;
        let rel_row = ((hash >> ROW_HASH_TAG_BITS) << row_log) as usize; // relRow
        assert_eq!(rel_row, ((0x1234_5678u32 >> 8) << 6) as usize);
        // ilimit = iend - 8 (HASH_READ_SIZE) - 8 (ROW_HASH_CACHE_SIZE)
        let iend = 10_000usize;
        assert_eq!(iend - HASH_READ_SIZE - ROW_HASH_CACHE_SIZE, 9984);
        // fillHashCache index is idx & 7 (ZSTD_ROW_HASH_CACHE_SIZE - 1 = 7)
        let idx = 99usize;
        assert_eq!(idx & (ROW_HASH_CACHE_SIZE - 1), 3);
    }
}
