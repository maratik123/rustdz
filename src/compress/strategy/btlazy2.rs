//! `BtLazy2` matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_btlazy2` (`zstd_lazy.c`, `search_binaryTree`, `depth=2`,
//! `ZSTD_noDict`).
//!
//! The strategy uses the tree-based DUBT matchfinder (not the column hash-chain
//! path used by greedy/lazy/lazy2): positions from `next_to_update` to `ip`
//! are inserted into the binary tree (`ZSTD_updateDUBT`), the tree is sorted
//! and searched (`ZSTD_DUBT_findBestMatch`), and the caller wraps it in the
//! depth-2 lazy loop (`ZSTD_compressBlock_lazy_generic`, `depth=2`,
//! `ZSTD_noDict`). The chain table for the tree holds one pair
//! `[nextCandidate, unsortedMark]` per bucket, like the column path.
//!
//! Repcodes: `rep[0] = 1`, `rep[1] = 4` (`repStartValue`). Sequences carry raw C
//! `offBase` values (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::error::Error;

use crate::common::{count_match, highbit32, offset_to_offbase, try_offbase_to_offset};
use crate::compress::hash_table::hash_ptr;
use crate::compress::match_common::{
    OFFSET_BASE_CANDIDATE, drain_repcodes, emit_sequence, repcode_first_match, repcode_match_at,
};
use crate::compress::params::MinMatch;
use crate::compress::params::MinMatch::{MinMatch4, MinMatch6};
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::greedy::{K_SEARCH_STRENGTH, write_back};

/// Mirrors C `ZSTD_DUBT_UNSORTED_MARK` (for the btlazy2 strategy, the unsorted
/// mark is encoded as `1`).
const HASH_READ_SIZE: usize = 8;

const ZSTD_DUBT_UNSORTED_MARK: u32 = 1;

/// Depth-1 gain approximation: `len * factor - highbit32(offBase) + base`.
fn gain(len: usize, factor: i32, offbase: u32, base: i32) -> i32 {
    let len_i = i32::try_from(len).unwrap_or(i32::MAX);
    len_i * factor - i32::try_from(highbit32(offbase)).unwrap_or(0) + base
}

/// noDict lowest-match-index helper: mirrors `ZSTD_getLowestMatchIndex`
/// (`lowLimit=0`, no dictionary) with the row path convention.
const fn window_low_local(curr: usize, max_distance: usize, valid: usize) -> usize {
    if curr - valid > max_distance {
        curr - max_distance
    } else {
        valid
    }
}

/// Binary-tree state shared between the DUBT insertion and the search.
struct BTState<'a> {
    data: &'a [u8],
    hash_log: u8,
    chain_log: u8,
    window_log: u8,
    search_log: u8,
    hash_table: &'a mut Vec<u32>,
    chain_table: &'a mut Vec<u32>, // 2*(1<<(chainLog-1)) entries
    next_to_update: usize,
}

#[derive(Clone, Copy)]
struct SearchInput {
    ip: usize,
    iend: usize,
    h: usize,
    curr: usize,
    window_low: usize,
    bt_low: usize,
    nb_compares: usize,
    off_base_found: u32,
}

impl BTState<'_> {
    const fn bt_mask(&self) -> usize {
        (1usize << (self.chain_log - 1)) - 1
    }

    const fn max_distance(&self) -> usize {
        1usize << self.window_log
    }

    /// Mirrors C `ZSTD_updateDUBT`: insert all positions from `next_to_update`
    /// up to (but not including) `target`.
    fn update_ds(&mut self, target: usize, mls: MinMatch) {
        let bt_mask = self.bt_mask();
        let mut idx = self.next_to_update;
        while idx < target {
            let h = hash_ptr(&self.data[idx..], self.hash_log, mls) as usize;
            let match_index = self.hash_table[h];
            let next_candidate_idx = 2 * (idx & bt_mask);
            let sort_mark_idx = next_candidate_idx + 1;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "block positions are always < 2^17 (128 KiB blocks)"
            )]
            {
                self.hash_table[h] = idx as u32;
            }
            self.chain_table[next_candidate_idx] = match_index;
            self.chain_table[sort_mark_idx] = ZSTD_DUBT_UNSORTED_MARK;
            idx += 1;
        }
        self.next_to_update = target;
    }

    /// Mirrors C `ZSTD_insertDUBT1` (noDict): sort one already inserted but
    /// unsorted position `curr`.
    fn insert_ds1(&mut self, curr: usize, iend: usize, mut nb_compares: u32, bt_low: usize) {
        let bt_mask = self.bt_mask();
        let mut smaller_ptr = 2 * (curr & bt_mask);
        let mut larger_ptr = smaller_ptr + 1;
        let mut match_index = self.chain_table[smaller_ptr];
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;
        let max_distance = self.max_distance();
        let window_valid = 0usize;
        let window_low = window_low_local(curr, max_distance, window_valid);
        while nb_compares > 0 && match_index as usize > window_low {
            nb_compares -= 1;
            let next_ptr = 2 * (match_index as usize & bt_mask);
            let mut match_length = common_smaller.min(common_larger);
            match_length += count_match(
                self.data,
                curr + match_length,
                match_index as usize + match_length,
                iend,
            );
            if curr + match_length == iend {
                break;
            }
            if self.data[match_index as usize + match_length] < self.data[curr + match_length] {
                // match is smaller than current
                self.chain_table[smaller_ptr] = match_index;
                common_smaller = match_length;
                if match_index as usize <= bt_low {
                    smaller_ptr = usize::MAX; // &dummy32
                    break;
                }
                smaller_ptr = next_ptr + 1;
                match_index = self.chain_table[next_ptr + 1];
            } else {
                // match is larger than current
                self.chain_table[larger_ptr] = match_index;
                common_larger = match_length;
                if match_index as usize <= bt_low {
                    larger_ptr = usize::MAX; // &dummy32
                    break;
                }
                larger_ptr = next_ptr;
                match_index = self.chain_table[next_ptr];
            }
        }
        if smaller_ptr != usize::MAX {
            self.chain_table[smaller_ptr] = 0;
        }
        if larger_ptr != usize::MAX {
            self.chain_table[larger_ptr] = 0;
        }
    }

    /// Mirrors C `ZSTD_DUBT_findBestMatch` (noDict). Returns the match length
    /// and the updated offBase (only overwritten on improvement).
    fn find_best_match(&mut self, ip: usize, iend: usize, mls: MinMatch) -> (usize, u32) {
        let off_base_found = OFFSET_BASE_CANDIDATE;
        let h = hash_ptr(&self.data[ip..], self.hash_log, mls) as usize;
        let match_index0 = self.hash_table[h] as usize;
        let curr = ip; // base is istart; positions are relative
        let max_distance = self.max_distance();
        let window_valid = 0usize;
        let window_low = window_low_local(curr, max_distance, window_valid);

        let bt_mask = self.bt_mask();
        let bt_low = curr.saturating_sub(bt_mask);
        let unsort_limit = bt_low.max(window_low);

        let (_match_index, previous_candidate, mut nb_candidates, nb_compares) =
            self.sweep_unsorted(match_index0, unsort_limit, bt_mask);

        let mut match_index = previous_candidate;
        self.sort_stacked_candidates(&mut match_index, bt_mask, &mut nb_candidates, iend, bt_low);

        let (best_length, off_base_found, match_end_idx) = self.search_longest_match(SearchInput {
            ip,
            iend,
            h,
            curr,
            window_low,
            bt_low,
            nb_compares,
            off_base_found,
        });

        // ensure nextToUpdate is increased
        self.next_to_update = match_end_idx - 8;
        (best_length, off_base_found)
    }

    /// Phase 1: walk the chain to the end of the unsorted candidates list,
    /// nullifying the last unsorted candidate if present. Returns
    /// `(match_index, previous_candidate, nb_candidates, nb_compares)`.
    fn sweep_unsorted(
        &mut self,
        mut match_index: usize,
        unsort_limit: usize,
        bt_mask: usize,
    ) -> (usize, usize, usize, usize) {
        let nb_compares = 1usize << self.search_log;
        let mut nb_candidates = nb_compares;
        let mut previous_candidate = 0usize;

        let mut next_candidate_idx = 2 * (match_index & bt_mask);
        let mut unsorted_mark_idx = next_candidate_idx + 1;

        // reach end of unsorted candidates list
        while match_index > unsort_limit
            && self.chain_table[unsorted_mark_idx] == ZSTD_DUBT_UNSORTED_MARK
            && nb_candidates > 1
        {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "block positions are always < 2^17 (128 KiB blocks)"
            )]
            {
                self.chain_table[unsorted_mark_idx] = previous_candidate as u32;
            }
            previous_candidate = match_index;
            match_index = self.chain_table[next_candidate_idx] as usize;
            next_candidate_idx = 2 * (match_index & bt_mask);
            unsorted_mark_idx = next_candidate_idx + 1;
            nb_candidates -= 1;
        }

        // nullify last candidate if it's still unsorted
        if match_index > unsort_limit
            && self.chain_table[unsorted_mark_idx] == ZSTD_DUBT_UNSORTED_MARK
        {
            self.chain_table[next_candidate_idx] = 0;
            self.chain_table[unsorted_mark_idx] = 0;
        }

        (match_index, previous_candidate, nb_candidates, nb_compares)
    }

    /// Phase 2: batch sort of the stacked candidates.
    fn sort_stacked_candidates(
        &mut self,
        match_index: &mut usize,
        bt_mask: usize,
        nb_candidates: &mut usize,
        iend: usize,
        bt_low: usize,
    ) {
        while *match_index > 0 {
            let next_candidate_idx_ptr = 2 * (*match_index & bt_mask) + 1;
            let next_candidate_idx = self.chain_table[next_candidate_idx_ptr] as usize;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "block positions are always < 2^17 (128 KiB blocks)"
            )]
            {
                self.insert_ds1(*match_index, iend, *nb_candidates as u32, bt_low);
            }
            *match_index = next_candidate_idx;
            *nb_candidates += 1;
        }
    }

    /// Phase 3: find the longest match, updating the unsorted markers.
    /// Returns `(best_length, off_base_found, match_end_idx)`.
    fn search_longest_match(&mut self, input: SearchInput) -> (usize, u32, usize) {
        let SearchInput {
            ip,
            iend,
            h,
            curr,
            window_low,
            bt_low,
            mut nb_compares,
            mut off_base_found,
        } = input;
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;
        let bt_mask = self.bt_mask();
        let mut smaller_ptr = 2 * (curr & bt_mask);
        let mut larger_ptr = smaller_ptr + 1;
        let mut match_end_idx = curr + 8 + 1;
        let mut best_length = 0usize;

        let mut match_index = self.hash_table[h] as usize;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions are always < 2^17 (128 KiB blocks)"
        )]
        {
            self.hash_table[h] = curr as u32;
        }

        while nb_compares > 0 && match_index > window_low {
            let next_ptr = 2 * (match_index & bt_mask);
            let mut match_length = common_smaller.min(common_larger);
            match_length += count_match(
                self.data,
                ip + match_length,
                match_index + match_length,
                iend,
            );
            if match_length > best_length {
                if match_length > match_end_idx - match_index {
                    match_end_idx = match_index + match_length;
                }
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions are always < 2^17 (128 KiB blocks)"
                )]
                if 4 * i32::try_from(match_length - best_length).unwrap_or(i32::MAX)
                    > i32::try_from(highbit32((curr - match_index + 1) as u32)).unwrap_or(0)
                        - i32::try_from(highbit32(off_base_found)).unwrap_or(0)
                {
                    best_length = match_length;
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "block positions are always < 2^17 (128 KiB blocks)"
                    )]
                    {
                        off_base_found = offset_to_offbase((curr - match_index) as u32);
                    }
                }
                if ip + match_length == iend {
                    break;
                }
            }
            if self.data[match_index + match_length] < self.data[ip + match_length] {
                // match is smaller than current
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions are always < 2^17 (128 KiB blocks)"
                )]
                {
                    self.chain_table[smaller_ptr] = match_index as u32;
                }
                common_smaller = match_length;
                if match_index <= bt_low {
                    smaller_ptr = usize::MAX; // &dummy32
                    break;
                }
                smaller_ptr = next_ptr + 1;
                match_index = self.chain_table[next_ptr + 1] as usize;
            } else {
                // match is larger than current
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions are always < 2^17 (128 KiB blocks)"
                )]
                {
                    self.chain_table[larger_ptr] = match_index as u32;
                }
                common_larger = match_length;
                if match_index <= bt_low {
                    larger_ptr = usize::MAX; // &dummy32
                    break;
                }
                larger_ptr = next_ptr;
                match_index = self.chain_table[next_ptr] as usize;
            }
            nb_compares -= 1;
        }

        if smaller_ptr != usize::MAX {
            self.chain_table[smaller_ptr] = 0;
        }
        if larger_ptr != usize::MAX {
            self.chain_table[larger_ptr] = 0;
        }

        (best_length, off_base_found, match_end_idx)
    }

    /// Mirrors C `ZSTD_BtFindBestMatch`. If `ip` is in the skipped area, returns 0.
    fn bt_find_best_match(&mut self, ip: usize, iend: usize, mls: MinMatch) -> (usize, u32) {
        if ip < self.next_to_update {
            return (0, OFFSET_BASE_CANDIDATE);
        }
        self.update_ds(ip, mls);
        self.find_best_match(ip, iend, mls)
    }
}

/// Mutable working state for the lazy2 loop.
struct Lazy2Work<'a> {
    data: &'a [u8],
    iend: usize,
    ilimit: usize,
    mls: MinMatch,
    anchor: usize,
    ip: usize,
    offset: [u32; 2],
    state: BTState<'a>,
    literals: &'a mut Vec<u8>,
    sequences: &'a mut Vec<CompressSeq>,
}

impl Lazy2Work<'_> {
    /// First search (depth 0); returns `Some((match_length, offbase, start))`
    /// or `None` when the position should be skipped (`ip += step; continue`).
    fn first_match(&mut self) -> Option<(usize, u32, usize)> {
        let mut offbase = 1u32; // REPCODE1_TO_OFFBASE
        let mut start = self.ip + 1;

        let mut match_length = repcode_first_match(self.data, self.ip, self.offset[0], self.iend);

        let (ml, offbase_found) = self.state.bt_find_best_match(self.ip, self.iend, self.mls);
        if ml > match_length {
            match_length = ml;
            start = self.ip;
            offbase = offbase_found;
        }

        if match_length < 4 {
            let step = ((self.ip - self.anchor) >> K_SEARCH_STRENGTH) + 1;
            self.ip += step;
            return None;
        }
        Some((match_length, offbase, start))
    }

    /// Depth >= 1 lazy loop: repeatedly tries repcode and search candidates.
    /// Returns final `(match_length, offbase, start)`.
    fn lazy_loop(
        &mut self,
        mut match_length: usize,
        mut offbase: u32,
        mut start: usize,
    ) -> (usize, u32, usize) {
        while self.ip < self.ilimit {
            self.ip += 1;
            let ml_rep = repcode_match_at(self.data, self.ip, self.offset[0], self.iend);
            if ml_rep > 0 {
                let gain2 = i32::try_from(ml_rep).unwrap_or(i32::MAX) * 3;
                let gain1 = gain(match_length, 3, offbase, 1);
                if ml_rep >= 4 && gain2 > gain1 {
                    match_length = ml_rep;
                    offbase = 1;
                    start = self.ip;
                }
            }
            let (ml2, ofb_candidate) = self.state.bt_find_best_match(self.ip, self.iend, self.mls);
            let gain2 = gain(ml2, 4, ofb_candidate, 0);
            let gain1 = gain(match_length, 4, offbase, 4);
            if ml2 >= 4 && gain2 > gain1 {
                match_length = ml2;
                offbase = ofb_candidate;
                start = self.ip;
                continue;
            }

            if self.ip < self.ilimit {
                self.ip += 1;
                let ml_rep = repcode_match_at(self.data, self.ip, self.offset[0], self.iend);
                if ml_rep > 0 {
                    let gain2 = i32::try_from(ml_rep).unwrap_or(i32::MAX) * 4;
                    let gain1 = gain(match_length, 4, offbase, 1);
                    if ml_rep >= 4 && gain2 > gain1 {
                        match_length = ml_rep;
                        offbase = 1;
                        start = self.ip;
                    }
                }
                let (ml2, ofb_candidate) =
                    self.state.bt_find_best_match(self.ip, self.iend, self.mls);
                let gain2 = gain(ml2, 4, ofb_candidate, 0);
                let gain1 = gain(match_length, 4, offbase, 7);
                if ml2 >= 4 && gain2 > gain1 {
                    match_length = ml2;
                    offbase = ofb_candidate;
                    start = self.ip;
                    continue;
                }
            }
            break;
        }
        (match_length, offbase, start)
    }

    /// Catch up the match start, store the sequence, drain repcodes.
    fn finish_stretch(
        &mut self,
        mut match_length: usize,
        offbase: u32,
        mut start: usize,
    ) -> Result<(), Error> {
        if let Some(offset) = try_offbase_to_offset(offbase) {
            while start > self.anchor
                && start > offset as usize
                && self.data[start - 1] == self.data[start - offset as usize - 1]
            {
                start -= 1;
                match_length += 1;
            }
            self.offset[1] = self.offset[0];
            self.offset[0] = offset;
        }

        let new_anchor = emit_sequence(
            self.literals,
            self.sequences,
            self.data,
            self.anchor,
            start,
            offbase,
            match_length,
        )?;
        self.anchor = new_anchor;
        self.ip = self.anchor;

        self.ip = drain_repcodes(
            self.data,
            self.ilimit,
            self.iend,
            self.ip,
            &mut self.offset,
            self.sequences,
        )?;
        self.anchor = self.ip;
        Ok(())
    }

    /// `while ip < ilimit` body.
    fn run(&mut self) -> Result<(), Error> {
        while self.ip < self.ilimit {
            let Some((match_length, offbase, start)) = self.first_match() else {
                continue;
            };
            let (match_length, offbase, start) = self.lazy_loop(match_length, offbase, start);
            self.finish_stretch(match_length, offbase, start)?;
        }
        self.literals
            .extend_from_slice(&self.data[self.anchor..self.iend]);
        Ok(())
    }
}

/// `BtLazy2` matchfinder: ported `ZSTD_compressBlock_btlazy2`.
/// Operates on the absolute segment `frame[start..end]`; tables persist across
/// calls (per job). `rep` and `next_to_update` are wrapper-owned: `rep` seeds
/// the repcode offsets (post-segment write-back into `rep`), and
/// `next_to_update` tracks the absolute insert cursor (written back at the end).
/// On the first call per job (tables empty), the prefix region is inserted
/// into the binary tree via the DUBT path — mirrors C
/// `ZSTD_loadDictionaryContent`'s btlazy2 case (`ZSTD_updateTree`).
/// Returns `(literals, sequences)` mirroring the greedy port contract.
/// Runs the column btlazy2 matchfinder on `frame[start..end]`. The segment
/// inputs are grouped in `ColumnSegmentInput`; the out-parameters
/// (literals, sequences) are passed by reference.
pub(crate) fn btlazy2_sequences(
    input: super::ColumnSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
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

    let first_call = hash_table.is_empty();
    if hash_table.is_empty() {
        hash_table.resize(1usize << params.hash_log.get(), 0);
    }
    if chain_table.is_empty() {
        chain_table.resize(1usize << params.chain_log.get(), 0);
    }

    // Prefix seeding, once per job: mirrors C
    // `ZSTD_loadDictionaryContent`'s btlazy2 path (`ZSTD_updateTree`).
    // Positions [0, prefix_len - HASH_READ_SIZE) are inserted into the DUBT,
    // then nextToUpdate is set to prefix_len.
    if first_call && prefix_len > 0 {
        let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        let bt_mask = (1usize << (params.chain_log.get() - 1)) - 1;
        let mut idx = 0usize;
        while idx < fi_end {
            let h = hash_ptr(&frame[idx..], params.hash_log.get(), mls) as usize;
            let match_index = hash_table[h];
            let next_candidate_idx = 2 * (idx & bt_mask);
            let sort_mark_idx = next_candidate_idx + 1;
            hash_table[h] = u32::try_from(idx).unwrap_or(u32::MAX);
            chain_table[next_candidate_idx] = match_index;
            chain_table[sort_mark_idx] = ZSTD_DUBT_UNSORTED_MARK;
            idx += 1;
        }
        *next_to_update = prefix_len;
    }

    // Initial noDict fixup (before the match loop). C:
    // `ip = istart + (dictAndPrefixLength == 0)` — only the first segment of a
    // job (start == prefix_len) skips one byte.
    let ip = if start == prefix_len {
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

    let state = BTState {
        data: frame,
        hash_log: params.hash_log.get(),
        chain_log: params.chain_log.get(),
        window_log: params.window_log.get(),
        search_log: params.search_log.get(),
        hash_table,
        chain_table,
        next_to_update: *next_to_update,
    };

    let mut work = Lazy2Work {
        data: frame,
        iend,
        ilimit,
        mls,
        anchor: start,
        ip,
        offset,
        state,
        literals,
        sequences,
    };
    work.run()?;

    write_back(
        rep,
        next_to_update,
        work.state.next_to_update,
        work.offset,
        offset_saved1,
        offset_saved2,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::REP_START;
    use crate::compress::params::CParams;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::parameters::Strategy;
    use crate::test_util::{
        assert_expected_literals, assert_seqs_match, assert_stored_literals, parse_fixture,
    };

    const FIXTURE: &str = include_str!("../../../tests/data/btlazy2/btlazy2-w17.txt");

    /// Standard `BtLazy2` test params (w17/c15/h16/s2/min-match 5).
    const fn test_params() -> CParams {
        CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::BtLazy2)
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn btlazy2_matches_c_reference_fixture() {
        let params = test_params();
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

        let parsed = parse_fixture(FIXTURE);

        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        btlazy2_sequences(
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
        .expect("btlazy2 should succeed");

        assert_seqs_match(&sequences, &parsed.expected_seqs);

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    #[test]
    fn btlazy2_tiny_block_returns_literals_only() {
        let params = test_params();
        let data = b"abcdefghij";
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        btlazy2_sequences(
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
        .expect("btlazy2 should succeed");
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences, []);
    }

    /// TDD (6.8.8.5): the LDM btlazy2 path must seed the DUBT tables for the
    /// prefix region before the first search (mirrors C
    /// `ZSTD_loadDictionaryContent`'s btlazy2 chain path), so chunk positions can
    /// match into the prefix. Verified by the tables holding a prefix-position
    /// entry after the call.
    #[test]
    fn btlazy2_prefix_seeding_fills_tables_for_prefix() {
        let frame = crate::compress::parity_fixtures::fill_deterministic(128 + 200);
        let prefix_len = 128usize;
        let params = test_params();
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = [0, 0, 0];
        let mut next_to_update = prefix_len;
        btlazy2_sequences(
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
        .expect("btlazy2 should succeed");
        let has_prefix_entry = hash_table
            .iter()
            .any(|&v| v > 0 && (v as usize) < prefix_len);
        assert!(
            has_prefix_entry,
            "prefix positions must be inserted into the tables (C loadDictionaryContent semantics)"
        );
    }

    /// TDD (6.8.8.5): literals + match bytes cover the segment exactly — the
    /// same accounting the LDM wrapper uses for its trailing literal run
    /// (`appended - internal_literal_sum`).
    #[test]
    fn btlazy2_literal_accounting_covers_segment() {
        let params = test_params();
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = 0usize;
        btlazy2_sequences(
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
        .expect("btlazy2 should succeed");
        let match_bytes: usize = sequences.iter().map(|s| s.match_length as usize).sum();
        assert_eq!(
            literals.len() + match_bytes,
            data.len(),
            "literals + matches must cover the segment"
        );
    }

    /// TDD (6.8.8.5): C keys the ip start off `dictAndPrefixLength == 0` — only
    /// the FIRST segment of a job skips one byte. For later segments
    /// (start > `prefix_len`) ip must start at `start`, not `start + 1`.
    /// Verified by literal accounting covering exactly the segment.
    #[test]
    fn btlazy2_ip_start_not_skipped_for_later_segment() {
        let params = test_params();
        let data = crate::compress::parity_fixtures::fill_deterministic(4096);
        let prefix_len = 128usize;
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = REP_START;
        let mut next_to_update = prefix_len;
        btlazy2_sequences(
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
        .expect("btlazy2 should succeed");
        let match_bytes: usize = sequences.iter().map(|s| s.match_length as usize).sum();
        let lit_bytes: usize = sequences
            .iter()
            .map(|s| s.literals_length as usize)
            .sum::<usize>()
            + literals.len();
        assert_eq!(lit_bytes + match_bytes, data.len() - prefix_len);
    }

    /// TDD (6.8.8.5): C's init clamp (noDict) saves the pre-clamp rep offsets
    /// that fall outside the window, then nulls them; on write-back, when the
    /// saved offset-1 became valid, the rotation swaps saved offsets. If the
    /// clamped offset never became valid, the saved value must be written back
    /// (not zeroed).
    #[test]
    fn btlazy2_init_clamp_saves_offsets() {
        let params = test_params();
        let data = crate::compress::parity_fixtures::fill_deterministic(64);
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = [10000, 10000, 8];
        let mut next_to_update = 0usize;
        btlazy2_sequences(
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
        .expect("btlazy2 should succeed");
        assert_eq!(
            rep[0], 10000,
            "clamped offset_1 must be saved and written back"
        );
        assert_eq!(
            rep[1], 10000,
            "clamped offset_2 must be saved and written back"
        );
    }
}
