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

use super::common::{
    K_SEARCH_STRENGTH, OFFSET_BASE_CANDIDATE, drain_repcodes, emit_sequence, repcode_first_match,
    repcode_match_at, write_back,
};
use crate::common::{count_match, highbit32, offset_to_offbase, try_offbase_to_offset};
use crate::compress::consts::HASH_READ_SIZE;
use crate::compress::hash_table::{ensure_table_size, hash_ptr};
use crate::compress::params::MinMatch;
use crate::compress::params::MinMatch::{MinMatch4, MinMatch6};
use crate::compress::sequences::CompressSeq;
use crate::error::Error;

/// Mirrors C `ZSTD_DUBT_UNSORTED_MARK` (for the btlazy2 strategy, the unsorted
/// mark is encoded as `1`).
const ZSTD_DUBT_UNSORTED_MARK: u32 = 1;

/// Depth-1 gain approximation: `len * factor - highbit32(offBase) + base`.
fn gain(len: usize, factor: i32, offbase: u32, base: i32) -> i32 {
    let len_i = i32::try_from(len).unwrap_or(i32::MAX);
    len_i * factor - i32::try_from(highbit32(offbase)).unwrap_or(0) + base
}

/// noDict lowest-match-index helper: mirrors `ZSTD_getLowestMatchIndex`
/// (`lowLimit=0`, no dictionary) with the row path convention.
const fn window_low_local(curr: u32, max_distance: u32, valid: u32) -> u32 {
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
    next_to_update: u32,
}

#[derive(Clone, Copy)]
struct SearchInput {
    ip: u32,
    iend: u32,
    h: u32,
    curr: u32,
    window_low: u32,
    bt_low: u32,
    nb_compares: u32,
    off_base_found: u32,
}

impl BTState<'_> {
    const fn bt_mask(&self) -> u32 {
        (1u32 << (self.chain_log - 1)) - 1
    }

    const fn max_distance(&self) -> u32 {
        1u32 << self.window_log
    }

    /// Mirrors C `ZSTD_updateDUBT`: insert all positions from `next_to_update`
    /// up to (but not including) `target`.
    fn update_ds(&mut self, target: u32, mls: MinMatch) {
        let bt_mask = self.bt_mask();
        let mut idx = self.next_to_update;
        while idx < target {
            let h = hash_ptr(&self.data[idx as usize..], self.hash_log, mls);
            let match_index = self.hash_table[h as usize];
            let next_candidate_idx = 2 * (idx & bt_mask);
            let sort_mark_idx = next_candidate_idx + 1;
            self.hash_table[h as usize] = idx;
            self.chain_table[next_candidate_idx as usize] = match_index;
            self.chain_table[sort_mark_idx as usize] = ZSTD_DUBT_UNSORTED_MARK;
            idx += 1;
        }
        self.next_to_update = target;
    }

    /// One tree step: store `match_index` in the chosen slot and advance to
    /// the next candidate, or mark the slot dummy (`u32::MAX`) when
    /// `match_index <= bt_low`. Returns the updated pointers and next match
    /// index, plus whether the walk must break.
    fn advance_tree_step(
        &mut self,
        mut smaller_ptr: u32,
        mut larger_ptr: u32,
        match_index: u32,
        next_ptr: u32,
        bt_low: u32,
        is_smaller: bool,
    ) -> (u32, u32, u32, bool) {
        if is_smaller {
            self.chain_table[smaller_ptr as usize] = match_index;
            if match_index <= bt_low {
                return (u32::MAX, larger_ptr, match_index, true); // &dummy32
            }
            smaller_ptr = next_ptr + 1;
            (
                smaller_ptr,
                larger_ptr,
                self.chain_table[(next_ptr + 1) as usize],
                false,
            )
        } else {
            self.chain_table[larger_ptr as usize] = match_index;
            if match_index <= bt_low {
                return (smaller_ptr, u32::MAX, match_index, true); // &dummy32
            }
            larger_ptr = next_ptr;
            (
                smaller_ptr,
                larger_ptr,
                self.chain_table[next_ptr as usize],
                false,
            )
        }
    }

    /// Mirrors C `ZSTD_insertDUBT1` (noDict): sort one already inserted but
    /// unsorted position `curr`.
    fn insert_ds1(&mut self, curr: u32, iend: u32, mut nb_compares: u32, bt_low: u32) {
        let bt_mask = self.bt_mask();
        let mut smaller_ptr = 2 * (curr & bt_mask);
        let mut larger_ptr = smaller_ptr + 1;
        let mut match_index = self.chain_table[smaller_ptr as usize];
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;
        let max_distance = self.max_distance();
        let window_valid = 0u32;
        let window_low = window_low_local(curr, max_distance, window_valid);
        while nb_compares > 0 && match_index > window_low {
            nb_compares -= 1;
            let next_ptr = 2 * (match_index & bt_mask);
            let mut match_length = common_smaller.min(common_larger);
            match_length += count_match(
                self.data,
                curr as usize + match_length,
                match_index as usize + match_length,
                iend as usize,
            );
            if curr as usize + match_length == iend as usize {
                break;
            }
            let is_smaller = self.data[match_index as usize + match_length]
                < self.data[curr as usize + match_length];
            if is_smaller {
                common_smaller = match_length;
            } else {
                common_larger = match_length;
            }
            let (next_smaller, next_larger, next_match, broke) = self.advance_tree_step(
                smaller_ptr,
                larger_ptr,
                match_index,
                next_ptr,
                bt_low,
                is_smaller,
            );
            smaller_ptr = next_smaller;
            larger_ptr = next_larger;
            match_index = next_match;
            if broke {
                break;
            }
        }
        if smaller_ptr != u32::MAX {
            self.chain_table[smaller_ptr as usize] = 0;
        }
        if larger_ptr != u32::MAX {
            self.chain_table[larger_ptr as usize] = 0;
        }
    }

    /// Mirrors C `ZSTD_DUBT_findBestMatch` (noDict). Returns the match length
    /// and the updated offBase (only overwritten on improvement).
    fn find_best_match(
        &mut self,
        ip: u32,
        iend: u32,
        mls: MinMatch,
    ) -> Result<(usize, u32), Error> {
        let off_base_found = OFFSET_BASE_CANDIDATE;
        let h = hash_ptr(&self.data[ip as usize..], self.hash_log, mls);
        let match_index0 = self.hash_table[h as usize];
        let curr = ip; // base is istart; positions are relative
        let max_distance = self.max_distance();
        let window_valid = 0u32;
        let window_low = window_low_local(curr, max_distance, window_valid);

        let bt_mask = self.bt_mask();
        let bt_low = curr.saturating_sub(bt_mask);
        let unsort_limit = bt_low.max(window_low);

        let (_match_index, previous_candidate, mut nb_candidates, nb_compares) =
            self.sweep_unsorted(match_index0, unsort_limit, bt_mask);

        let mut match_index = previous_candidate;
        self.sort_stacked_candidates(&mut match_index, bt_mask, &mut nb_candidates, iend, bt_low);

        let (best_length, off_base_found, match_end_idx) =
            self.search_longest_match(SearchInput {
                ip,
                iend,
                h,
                curr,
                window_low,
                bt_low,
                nb_compares,
                off_base_found,
            })?;

        // ensure nextToUpdate is increased
        self.next_to_update = match_end_idx - 8;
        Ok((best_length, off_base_found))
    }

    /// Phase 1: walk the chain to the end of the unsorted candidates list,
    /// nullifying the last unsorted candidate if present. Returns
    /// `(match_index, previous_candidate, nb_candidates, nb_compares)`.
    fn sweep_unsorted(
        &mut self,
        mut match_index: u32,
        unsort_limit: u32,
        bt_mask: u32,
    ) -> (u32, u32, u32, u32) {
        let nb_compares = 1u32 << self.search_log;
        let mut nb_candidates = nb_compares;
        let mut previous_candidate = 0u32;

        let mut next_candidate_idx = 2 * (match_index & bt_mask);
        let mut unsorted_mark_idx = next_candidate_idx + 1;

        // reach end of unsorted candidates list
        while match_index > unsort_limit
            && self.chain_table[unsorted_mark_idx as usize] == ZSTD_DUBT_UNSORTED_MARK
            && nb_candidates > 1
        {
            self.chain_table[unsorted_mark_idx as usize] = previous_candidate;
            previous_candidate = match_index;
            match_index = self.chain_table[next_candidate_idx as usize];
            next_candidate_idx = 2 * (match_index & bt_mask);
            unsorted_mark_idx = next_candidate_idx + 1;
            nb_candidates -= 1;
        }

        // nullify last candidate if it's still unsorted
        if match_index > unsort_limit
            && self.chain_table[unsorted_mark_idx as usize] == ZSTD_DUBT_UNSORTED_MARK
        {
            self.chain_table[next_candidate_idx as usize] = 0;
            self.chain_table[unsorted_mark_idx as usize] = 0;
        }

        (match_index, previous_candidate, nb_candidates, nb_compares)
    }

    /// Phase 2: batch sort of the stacked candidates.
    fn sort_stacked_candidates(
        &mut self,
        match_index: &mut u32,
        bt_mask: u32,
        nb_candidates: &mut u32,
        iend: u32,
        bt_low: u32,
    ) {
        while *match_index > 0 {
            let next_candidate_idx_ptr = 2 * (*match_index & bt_mask) + 1;
            let next_candidate_idx = self.chain_table[next_candidate_idx_ptr as usize];
            self.insert_ds1(*match_index, iend, *nb_candidates, bt_low);
            *match_index = next_candidate_idx;
            *nb_candidates += 1;
        }
    }

    /// Phase 3: find the longest match, updating the unsorted markers.
    /// Returns `(best_length, off_base_found, match_end_idx)`.
    fn search_longest_match(&mut self, input: SearchInput) -> Result<(usize, u32, u32), Error> {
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

        let mut match_index = self.hash_table[h as usize];
        self.hash_table[h as usize] = curr;

        while nb_compares > 0 && match_index > window_low {
            let next_ptr = 2 * (match_index & bt_mask);
            let mut match_length = common_smaller.min(common_larger);
            match_length += count_match(
                self.data,
                ip as usize + match_length,
                match_index as usize + match_length,
                iend as usize,
            );
            if match_length > best_length {
                if match_length > (match_end_idx as usize).saturating_sub(match_index as usize) {
                    match_end_idx = match_index
                        + u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?;
                }
                if 4 * i32::try_from(match_length - best_length).unwrap_or(i32::MAX)
                    > i32::try_from(highbit32(curr - match_index + 1)).unwrap_or(0)
                        - i32::try_from(highbit32(off_base_found)).unwrap_or(0)
                {
                    best_length = match_length;
                    off_base_found = offset_to_offbase(curr - match_index);
                }
                if ip as usize + match_length == iend as usize {
                    break;
                }
            }
            let is_smaller = self.data[match_index as usize + match_length]
                < self.data[ip as usize + match_length];
            if is_smaller {
                common_smaller = match_length;
            } else {
                common_larger = match_length;
            }
            let (next_smaller, next_larger, next_match, broke) = self.advance_tree_step(
                smaller_ptr,
                larger_ptr,
                match_index,
                next_ptr,
                bt_low,
                is_smaller,
            );
            smaller_ptr = next_smaller;
            larger_ptr = next_larger;
            match_index = next_match;
            if broke {
                break;
            }
            nb_compares -= 1;
        }

        if smaller_ptr != u32::MAX {
            self.chain_table[smaller_ptr as usize] = 0;
        }
        if larger_ptr != u32::MAX {
            self.chain_table[larger_ptr as usize] = 0;
        }

        Ok((best_length, off_base_found, match_end_idx))
    }

    /// Mirrors C `ZSTD_BtFindBestMatch`. If `ip` is in the skipped area, returns 0.
    fn bt_find_best_match(
        &mut self,
        ip: usize,
        iend: usize,
        mls: MinMatch,
    ) -> Result<(usize, u32), Error> {
        if ip < self.next_to_update as usize {
            return Ok((0, OFFSET_BASE_CANDIDATE));
        }
        let ip_u32 = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
        let iend_u32 = u32::try_from(iend).map_err(|_| Error::InvalidBlock)?;
        self.update_ds(ip_u32, mls);
        self.find_best_match(ip_u32, iend_u32, mls)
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
    fn first_match(&mut self) -> Result<Option<(usize, u32, usize)>, Error> {
        let mut offbase = 1u32; // REPCODE1_TO_OFFBASE
        let mut start = self.ip + 1;

        let mut match_length = repcode_first_match(self.data, self.ip, self.offset[0], self.iend);

        let (ml, offbase_found) = self
            .state
            .bt_find_best_match(self.ip, self.iend, self.mls)?;
        if ml > match_length {
            match_length = ml;
            start = self.ip;
            offbase = offbase_found;
        }

        if match_length < 4 {
            let step = ((self.ip - self.anchor) >> K_SEARCH_STRENGTH) + 1;
            self.ip += step;
            return Ok(None);
        }
        Ok(Some((match_length, offbase, start)))
    }

    /// Depth >= 1 lazy loop: repeatedly tries repcode and search candidates.
    /// Returns final `(match_length, offbase, start)`.
    fn lazy_loop(
        &mut self,
        mut match_length: usize,
        mut offbase: u32,
        mut start: usize,
    ) -> Result<(usize, u32, usize), Error> {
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
            let (ml2, ofb_candidate) = self
                .state
                .bt_find_best_match(self.ip, self.iend, self.mls)?;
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
                let (ml2, ofb_candidate) = self
                    .state
                    .bt_find_best_match(self.ip, self.iend, self.mls)?;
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
        Ok((match_length, offbase, start))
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
            let Some((match_length, offbase, start)) = self.first_match()? else {
                continue;
            };
            let (match_length, offbase, start) = self.lazy_loop(match_length, offbase, start)?;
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
        ..
    } = input;
    let mls = params.min_match.clamp(MinMatch4, MinMatch6);
    let window_size = 1usize << params.window_log.get();
    let iend = end;
    let ilimit = iend.saturating_sub(8);

    let first_call = ensure_table_size(hash_table, params.hash_log.get());
    ensure_table_size(chain_table, params.chain_log.get());

    // Prefix seeding, once per job: mirrors C
    // `ZSTD_loadDictionaryContent`'s btlazy2 path (`ZSTD_updateTree`).
    // Positions [0, prefix_len - HASH_READ_SIZE) are inserted into the DUBT,
    // then nextToUpdate is set to prefix_len.
    if first_call && prefix_len > 0 {
        let prefix_len_u32 = u32::try_from(prefix_len).map_err(|_| Error::InvalidBlock)?;
        let fi_end = prefix_len_u32
            .saturating_sub(u32::try_from(HASH_READ_SIZE).map_err(|_| Error::InvalidBlock)?);
        let bt_mask = (1u32 << (params.chain_log.get() - 1)) - 1;
        let mut idx = 0u32;
        while idx < fi_end {
            let h = hash_ptr(&frame[idx as usize..], params.hash_log.get(), mls);
            let match_index = hash_table[h as usize];
            let next_candidate_idx = 2 * (idx & bt_mask);
            let sort_mark_idx = next_candidate_idx + 1;
            hash_table[h as usize] = idx;
            chain_table[next_candidate_idx as usize] = match_index;
            chain_table[sort_mark_idx as usize] = ZSTD_DUBT_UNSORTED_MARK;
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
        next_to_update: u32::try_from(*next_to_update).map_err(|_| Error::InvalidBlock)?,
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
        work.state.next_to_update as usize,
        work.offset,
        offset_saved1,
        offset_saved2,
    );
    Ok(())
}

#[cfg(test)]
mod tests;
