//! DUBT all-matches finder — faithful port of the C reference
//! `ZSTD_selectBtGetAllMatches` / `ZSTD_btGetAllMatches_internal` (`zstd_opt.c`,
//! noDict only).
//!
//! Unlike `btlazy2` (best-match), this returns **all** matches with lens >= minMatch:
//! positions are inserted into a binary tree over `chainTable` (`insert_bt1`
//! via `update_tree`), then the tree is searched (`insert_bt_and_get_all_matches`)
//! with the repcode candidate checked first.
//!
//! Position bookkeeping mirrors the C reference's referential: position 2 is the
//! first byte of the source (`ZSTD_WINDOW_START_INDEX` = 2); data index `i` is
//! the C position `i + 2`. Internally callers pass `i` (data index); all tree
//! comparisons happen in C referential.
//!
//! Scope: noDict only (no dictionary). HC3 match finder enabled for mls == 3.
//! `mls` = clamp(minMatch, 3, 6).

#![expect(
    clippy::cast_possible_truncation,
    reason = "block positions and lens are < 2^24 (128 KiB blocks)"
)]

use crate::common::{count_match, read_le32};
use crate::compress::hash_table::hash_ptr;
use crate::compress::params::CParams;
use crate::compress::strategy::greedy::{REP_NUM, offset_to_offbase};

/// Mirrors `ZSTD_WINDOW_START_INDEX` (2).
const WINDOW_START_INDEX: usize = 2;

/// Mirrors `ZSTD_OPT_NUM` (1 << 12).
const ZSTD_OPT_NUM: usize = 1 << 12;

/// Mirrors `ZSTD_readMINMATCH(memPtr, 4)` (minMatch == 4 for mls != 3).
fn read_min_match(data: &[u8], index: usize, min_match: u32) -> u32 {
    match min_match {
        3 => read_le32(data, index) << 8,
        _ => read_le32(data, index),
    }
}

/// Mirrors `ZSTD_getLowestMatchIndex` (noDict, loadedDictEnd == 0).
const fn get_lowest_match_index(curr_c: usize, low_limit: usize, window_log: u32) -> usize {
    let max_distance = 1usize << window_log;
    if curr_c - low_limit > max_distance {
        curr_c - max_distance
    } else {
        low_limit
    }
}

/// A match found by the finder: `off` is an offBase (`OFFSET_TO_OFFBASE` /
/// `REPCODE_TO_OFFBASE`) and `len` is the match length in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FoundMatch {
    pub off: u32,
    pub len: u32,
}

/// State shared between tree insertion and search (noDict). Owned tables;
/// the data slice is passed per call so the finder can persist across blocks
/// of a frame (frame-relative positions).
pub(crate) struct BtOptFinder {
    hash_log: u32,
    chain_log: u32,
    window_log: u32,
    search_log: u32,
    target_length: u32,
    hash_table: Vec<u32>,
    chain_table: Vec<u32>,
    hash_log3: u32,
    hash_table3: Vec<u32>,
    next_to_update: usize,  // C referential: data index + WINDOW_START_INDEX
    next_to_update3: usize, // C referential, HC3 table fill cursor
    /// Window low limit (C referential: content index + `WINDOW_START_INDEX` + `base_shift`),
    /// monotonically raised per block (C `window->lowLimit`).
    window_low_limit: usize,
    /// Window base shift accumulated via `ZSTD_initStats_ultra` (C
    /// `window->base -= srcSize`). All C-referential values in this finder
    /// (table entries, `next_to_update`, `window_low_limit`) include this
    /// cumulative offset; tree entries from before the shift are stale but
    /// filtered by `window_low_limit` (mirrors "forget the history").
    base_shift: usize,
}

/// Per-iteration state for the byte-comparison step shared by the two
/// binary-tree search loops.
struct StepContext<'a> {
    data: &'a [u8],
    ip_idx: usize,
    match_idx: usize,
    match_index: usize,
    match_length: usize,
    next_ptr: usize,
    bt_low: usize,
    smaller_ptr: usize,
    larger_ptr: usize,
}

/// Outcome of `tree_byte_step` applied to the caller's tracking state:
/// `Smaller`/`Larger` continue (the caller re-reads the advanced pointers
/// from `ctx` and the new match index), `Break(true/false)` sets the dummy
/// flag and breaks the loop. Returns `Some(true)` for the smaller-dummy
/// break, `Some(false)` for the larger-dummy break, `None` to continue.
#[expect(
    clippy::too_many_arguments,
    reason = "carries the full step-tracking state"
)]
fn step_and_track(
    chain_table: &mut [u32],
    ctx: &mut StepContext<'_>,
    common_smaller: &mut usize,
    common_larger: &mut usize,
    smaller_ptr: &mut usize,
    larger_ptr: &mut usize,
    smaller_dummy: &mut bool,
    larger_dummy: &mut bool,
    match_index: &mut usize,
) -> Option<bool> {
    let match_length = ctx.match_length;
    match tree_byte_step(chain_table, ctx) {
        ByteStep::Smaller { match_index: mi } => {
            *common_smaller = match_length;
            *smaller_ptr = ctx.smaller_ptr;
            *match_index = mi;
            None
        }
        ByteStep::Larger { match_index: mi } => {
            *common_larger = match_length;
            *larger_ptr = ctx.larger_ptr;
            *match_index = mi;
            None
        }
        ByteStep::Break(smaller) => {
            if smaller {
                *smaller_dummy = true;
            } else {
                *larger_dummy = true;
            }
            Some(smaller)
        }
    }
}

/// Shared result of the byte-level step: either the loop must continue
/// (advanced pointers and next match slot) or it must break (dummy-slot match).
enum ByteStep {
    Smaller {
        match_index: usize,
    },
    Larger {
        match_index: usize,
    },
    /// `true` = smaller dummy, `false` = larger dummy.
    Break(bool),
}

/// Mirrors the byte-comparison block of the two binary-tree search loops:
/// stores `match_index` into the chain table at the smaller/larger slot and
/// advances the matching pointer (or reports the dummy break). Caller sets the
/// `common_smaller`/`common_larger` tracking and the dummy flag.
fn tree_byte_step(chain_table: &mut [u32], ctx: &mut StepContext<'_>) -> ByteStep {
    let byte_ip = ctx
        .data
        .get(ctx.ip_idx + ctx.match_length)
        .copied()
        .unwrap_or(0);
    let byte_match = ctx
        .data
        .get(ctx.match_idx + ctx.match_length)
        .copied()
        .unwrap_or(0);
    if byte_match < byte_ip {
        chain_table[ctx.smaller_ptr] = ctx.match_index as u32;
        if ctx.match_index <= ctx.bt_low {
            return ByteStep::Break(true);
        }
        ctx.smaller_ptr = ctx.next_ptr + 1;
        let match_index = chain_table[ctx.next_ptr + 1] as usize;
        ByteStep::Smaller { match_index }
    } else {
        chain_table[ctx.larger_ptr] = ctx.match_index as u32;
        if ctx.match_index <= ctx.bt_low {
            return ByteStep::Break(false);
        }
        ctx.larger_ptr = ctx.next_ptr;
        let match_index = chain_table[ctx.next_ptr] as usize;
        ByteStep::Larger { match_index }
    }
}

impl BtOptFinder {
    pub(crate) fn new(params: &CParams) -> Self {
        let hash_table = vec![0u32; 1usize << params.hash_log];
        let chain_table = vec![0u32; 1usize << params.chain_log];
        // C reference: hashLog3 = min(17, windowLog) when minMatch == 3 (CCtx path)
        let hash_log3 = if params.min_match == 3 {
            params.window_log.min(17)
        } else {
            0
        };
        let hash_table3 = if hash_log3 > 0 {
            vec![0u32; 1usize << hash_log3]
        } else {
            Vec::new()
        };
        Self {
            hash_log: params.hash_log,
            chain_log: params.chain_log,
            window_log: params.window_log,
            search_log: params.search_log,
            target_length: params.target_length,
            hash_table,
            chain_table,
            hash_log3,
            hash_table3,
            next_to_update: WINDOW_START_INDEX,
            next_to_update3: WINDOW_START_INDEX,
            window_low_limit: WINDOW_START_INDEX,
            base_shift: 0,
        }
    }

    pub(crate) const fn base_shift(&self) -> usize {
        self.base_shift
    }

    /// Mirrors the four `ZSTD_initStats_ultra` window mutations for a seed pass
    /// over `src_size` bytes (`window->base -= srcSize`; `dictLimit += srcSize`;
    /// `lowLimit = dictLimit`; `nextToUpdate = dictLimit`). Entropy stats and the
    /// finder history are kept; the seed pass's own sequence store is discarded.
    pub(crate) const fn apply_init_stats_mutations(&mut self, src_size: usize) {
        self.base_shift += src_size;
        let limit = WINDOW_START_INDEX + src_size;
        self.window_low_limit = limit;
        self.next_to_update = limit;
        self.next_to_update3 = limit;
    }

    /// C referential next tree position to insert (data index + `WINDOW_START_INDEX`).
    pub(crate) const fn next_to_update(&self) -> usize {
        self.next_to_update
    }

    /// Data-relative next tree position to insert (0 = first byte).
    #[cfg(test)]
    pub(crate) const fn next_to_update_data_relative(&self) -> usize {
        self.next_to_update.saturating_sub(WINDOW_START_INDEX)
    }

    /// Mirrors the C dict-load path's final `ms->nextToUpdate = (iend - base)`.
    pub(crate) const fn set_next_to_update_c_referential(&mut self, value: usize) {
        self.next_to_update = value;
        self.next_to_update3 = value;
    }

    pub(crate) const fn set_window_low_limit(&mut self, value: usize) {
        self.window_low_limit = value;
    }

    const fn bt_mask(&self) -> usize {
        (1usize << (self.chain_log - 1)) - 1
    }

    /// Writes 0 into the trailing smaller/larger chain slots that were not
    /// marked as dummy (mirrors the `if (!smallerDummy) chainTable[smallerPtr] = 0` pair).
    fn zero_chain_tail(
        &mut self,
        smaller_ptr: usize,
        larger_ptr: usize,
        smaller_dummy: bool,
        larger_dummy: bool,
    ) {
        if !smaller_dummy {
            self.chain_table[smaller_ptr] = 0;
        }
        if !larger_dummy {
            self.chain_table[larger_ptr] = 0;
        }
    }

    /// Mirrors C `ZSTD_insertBt1` for the noDict case. `pos_c` is the position
    /// being inserted (C referential), `target_c` the C referential target (the
    /// position updateTree is filling up to), `i_limit` the data-relative end
    /// of the buffer, `mls` the matchfinder class. Returns the number of
    /// positions to skip (`idx += forward`).
    fn insert_bt1(
        &mut self,
        data: &[u8],
        pos_c: usize,
        target_c: usize,
        i_limit: usize,
        mls: u32,
    ) -> usize {
        let bt_mask = self.bt_mask();
        let bt_low = pos_c.saturating_sub(bt_mask);
        let data_idx = pos_c - WINDOW_START_INDEX - self.base_shift;
        let h = hash_ptr(&data[data_idx..], self.hash_log, mls) as usize;
        let mut match_index = self.hash_table[h] as usize;
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;
        // windowLow is based on target (fill-to-target requirement)
        let window_low = get_lowest_match_index(target_c, self.window_low_limit, self.window_log);
        // C referential: curr+8+1
        let mut match_end_idx = pos_c as u32 + 8 + 1;
        let mut best_length = 8usize;
        let mut nb_compares = 1usize << self.search_log;

        self.hash_table[h] = pos_c as u32;

        let mut smaller_ptr = 2 * (pos_c & bt_mask);
        let mut larger_ptr = smaller_ptr + 1;
        let mut smaller_dummy = false;
        let mut larger_dummy = false;

        while nb_compares > 0 && match_index >= window_low {
            nb_compares -= 1;
            let next_ptr = 2 * (match_index & bt_mask);
            let mut match_length = common_smaller.min(common_larger);
            let match_idx = match_index - WINDOW_START_INDEX - self.base_shift;
            match_length += count_match(
                data,
                data_idx + match_length,
                match_idx + match_length,
                i_limit,
            );

            if match_length > best_length {
                best_length = match_length;
                if match_length > match_end_idx.saturating_sub(match_index as u32) as usize {
                    match_end_idx = match_index as u32 + match_length as u32;
                }
            }

            if data_idx + match_length == i_limit {
                break;
            }

            let mut ctx = StepContext {
                data,
                ip_idx: data_idx,
                match_idx,
                match_index,
                match_length,
                next_ptr,
                bt_low,
                smaller_ptr,
                larger_ptr,
            };
            if step_and_track(
                &mut self.chain_table,
                &mut ctx,
                &mut common_smaller,
                &mut common_larger,
                &mut smaller_ptr,
                &mut larger_ptr,
                &mut smaller_dummy,
                &mut larger_dummy,
                &mut match_index,
            )
            .is_some()
            {
                break;
            }
        }

        self.zero_chain_tail(smaller_ptr, larger_ptr, smaller_dummy, larger_dummy);

        let positions = if best_length > 384 {
            192usize.min(best_length - 384)
        } else {
            0
        };
        let forward = match_end_idx.saturating_sub((pos_c as u32) + 8) as usize;
        forward.max(positions)
    }

    /// Mirrors C `ZSTD_updateTree_internal` (noDict). Fills the tree up to
    /// (not including) `target` (data-relative).
    pub(crate) fn update_tree(&mut self, data: &[u8], target: usize, i_limit: usize, mls: u32) {
        let target_c = target + WINDOW_START_INDEX + self.base_shift;
        let mut idx = self.next_to_update;
        while idx < target_c {
            let forward = self.insert_bt1(data, idx, target_c, i_limit, mls);
            idx += forward.max(1);
        }
        self.next_to_update = target_c;
    }

    /// repcode check first phase: pushes repcode matches into `matches`.
    /// Returns `true` when an early return is required by C (sufficient length
    /// or match reaching `i_limit`); otherwise `false`.
    #[expect(clippy::too_many_arguments, reason = "carries the match-finder context")]
    fn repcode_check(
        &self,
        data: &[u8],
        ip_idx: usize,
        i_limit: usize,
        rep: [u32; REP_NUM as usize],
        ll0: u32,
        curr: usize,
        min_match: u32,
        window_low: usize,
        sufficient_len: usize,
        best_length: &mut usize,
        matches: &mut Vec<FoundMatch>,
        mnum: &mut usize,
    ) -> bool {
        let last_r = REP_NUM as usize + ll0 as usize;
        let mut rep_code = ll0 as usize;
        while rep_code < last_r {
            let rep_offset = if rep_code as u32 == REP_NUM {
                rep[0].saturating_sub(1)
            } else {
                rep[rep_code]
            };
            let rep_index = curr.saturating_sub(rep_offset as usize);
            // intentional unsigned semantics: repOffset-1 < curr-dictLimit
            let rep_len = if (rep_offset.wrapping_sub(1) as usize)
                < curr.saturating_sub(WINDOW_START_INDEX + self.base_shift)
                && rep_index >= window_low
                && read_min_match(data, ip_idx, min_match)
                    == read_min_match(
                        data,
                        ip_idx.saturating_sub(rep_offset as usize),
                        min_match,
                    ) {
                count_match(
                    data,
                    ip_idx + min_match as usize,
                    ip_idx + min_match as usize - rep_offset as usize,
                    i_limit,
                ) + min_match as usize
            } else {
                0 // noDict: the else branch leaves rep_len = 0
            };
            if rep_len > *best_length {
                *best_length = rep_len;
                matches.push(FoundMatch {
                    off: (rep_code - ll0 as usize + 1) as u32,
                    len: rep_len as u32,
                });
                *mnum += 1;
                if rep_len > sufficient_len || ip_idx + rep_len == i_limit {
                    return true;
                }
            }
            rep_code += 1;
        }
        false
    }

    /// HC3 match finder (mls == 3) phase. Returns `true` on early return.
    #[expect(clippy::too_many_arguments, reason = "carries the match-finder context")]
    fn hc3_match(
        &mut self,
        data: &[u8],
        ip_idx: usize,
        i_limit: usize,
        curr: usize,
        match_low: usize,
        mls: u32,
        sufficient_len: usize,
        best_length: &mut usize,
        matches: &mut Vec<FoundMatch>,
        mnum: &mut usize,
    ) -> bool {
        if mls != 3 || *best_length >= 3 {
            return false;
        }
        let mut idx = self.next_to_update3;
        // Fill entries stale from before the base shift (ZSTD_initStats_ultra)
        // would reference positions before the window start — skip them;
        // C's hashTable3 stale entries are filtered by `match_low` anyway.
        let min_idx = WINDOW_START_INDEX + self.base_shift;
        if idx < min_idx {
            idx = min_idx;
        }
        while idx < curr {
            let h3 = hash_ptr(
                &data[idx - WINDOW_START_INDEX - self.base_shift..],
                self.hash_log3,
                3,
            ) as usize;
            self.hash_table3[h3] = idx as u32;
            idx += 1;
        }
        self.next_to_update3 = curr;
        let h3 = hash_ptr(&data[ip_idx..], self.hash_log3, 3) as usize;
        let match_index3 = self.hash_table3[h3] as usize;
        if match_index3 >= match_low && curr - match_index3 < (1 << 18) {
            let match_idx = match_index3 - WINDOW_START_INDEX - self.base_shift;
            let mlen = count_match(data, ip_idx, match_idx, i_limit);
            if mlen >= 3 {
                *best_length = mlen;
                matches.push(FoundMatch {
                    off: offset_to_offbase((curr - match_index3) as u32),
                    len: mlen as u32,
                });
                *mnum = 1;
                if mlen > sufficient_len || ip_idx + mlen == i_limit {
                    // skip insertion
                    self.next_to_update = curr + 1;
                    return true;
                }
            }
        }
        false
    }

    /// BT-chain walk: iterates the candidate tree updating matches.
    #[expect(clippy::too_many_arguments, reason = "carries the match-finder context")]
    fn bt_chain_walk(
        &mut self,
        data: &[u8],
        ip_idx: usize,
        i_limit: usize,
        curr: usize,
        bt_mask: usize,
        bt_low: usize,
        match_low: usize,
        nb_compares: usize,
        common_smaller: &mut usize,
        common_larger: &mut usize,
        smaller_ptr: &mut usize,
        larger_ptr: &mut usize,
        smaller_dummy: &mut bool,
        larger_dummy: &mut bool,
        match_index: &mut usize,
        match_end_idx: &mut u32,
        best_length: &mut usize,
        matches: &mut Vec<FoundMatch>,
        mnum: &mut usize,
    ) {
        let mut nb_compares = nb_compares;
        while nb_compares > 0 && *match_index >= match_low {
            nb_compares -= 1;
            let next_ptr = 2 * (*match_index & bt_mask);
            let mut match_length = (*common_smaller).min(*common_larger);
            let match_idx = *match_index - WINDOW_START_INDEX - self.base_shift;
            match_length += count_match(
                data,
                ip_idx + match_length,
                match_idx + match_length,
                i_limit,
            );

            if match_length > *best_length {
                if match_length > match_end_idx.saturating_sub(*match_index as u32) as usize {
                    *match_end_idx = *match_index as u32 + match_length as u32;
                }
                *best_length = match_length;
                matches.push(FoundMatch {
                    off: offset_to_offbase((curr - *match_index) as u32),
                    len: match_length as u32,
                });
                *mnum += 1;
                if match_length > ZSTD_OPT_NUM || ip_idx + match_length == i_limit {
                    break;
                }
            }

            let mut ctx = StepContext {
                data,
                ip_idx,
                match_idx,
                match_index: *match_index,
                match_length,
                next_ptr,
                bt_low,
                smaller_ptr: *smaller_ptr,
                larger_ptr: *larger_ptr,
            };
            if step_and_track(
                &mut self.chain_table,
                &mut ctx,
                common_smaller,
                common_larger,
                smaller_ptr,
                larger_ptr,
                smaller_dummy,
                larger_dummy,
                match_index,
            )
            .is_some()
            {
                break;
            }
        }
    }

    /// Mirrors C `ZSTD_insertBtAndGetAllMatches` (noDict, mls != 3). `ip_idx`
    /// is the data index being searched; `i_limit` is the data-relative buffer
    /// end. Returns the found matches (off = offBase, len in bytes); may early
    /// return without updating `next_to_update`.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors ZSTD_insertBtAndGetAllMatches argument set"
    )]
    fn insert_bt_and_get_all_matches(
        &mut self,
        data: &[u8],
        ip_idx: usize,
        i_limit: usize,
        rep: [u32; REP_NUM as usize],
        ll0: u32,
        length_to_beat: u32,
        mls: u32,
    ) -> (Vec<FoundMatch>, usize) {
        let bt_mask = self.bt_mask();
        let curr = ip_idx + WINDOW_START_INDEX + self.base_shift;
        let min_match = if mls == 3 { 3 } else { 4 };
        let sufficient_len = self.target_length.min((ZSTD_OPT_NUM - 1) as u32) as usize;
        let h = hash_ptr(&data[ip_idx..], self.hash_log, mls) as usize;
        let mut match_index = self.hash_table[h] as usize;
        let bt_low = curr.saturating_sub(bt_mask);
        let window_low = get_lowest_match_index(curr, self.window_low_limit, self.window_log);
        let match_low = if window_low == 0 { 1 } else { window_low };
        let smaller_ptr = 2 * (curr & bt_mask);
        let larger_ptr = smaller_ptr + 1;
        let mut match_end_idx = curr as u32 + 8 + 1;
        let mut mnum = 0usize;
        let nb_compares = 1usize << self.search_log;
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;
        let mut best_length = length_to_beat.saturating_sub(1) as usize;
        let mut matches = Vec::new();

        if self.repcode_check(
            data,
            ip_idx,
            i_limit,
            rep,
            ll0,
            curr,
            min_match,
            window_low,
            sufficient_len,
            &mut best_length,
            &mut matches,
            &mut mnum,
        ) {
            return (matches, mnum);
        }

        if self.hc3_match(
            data,
            ip_idx,
            i_limit,
            curr,
            match_low,
            mls,
            sufficient_len,
            &mut best_length,
            &mut matches,
            &mut mnum,
        ) {
            return (matches, mnum);
        }

        // hashTable[h] = curr (Update Hash Table)
        self.hash_table[h] = curr as u32;

        let mut smaller_ptr = smaller_ptr;
        let mut larger_ptr = larger_ptr;
        let mut smaller_dummy = false;
        let mut larger_dummy = false;

        self.bt_chain_walk(
            data,
            ip_idx,
            i_limit,
            curr,
            bt_mask,
            bt_low,
            match_low,
            nb_compares,
            &mut common_smaller,
            &mut common_larger,
            &mut smaller_ptr,
            &mut larger_ptr,
            &mut smaller_dummy,
            &mut larger_dummy,
            &mut match_index,
            &mut match_end_idx,
            &mut best_length,
            &mut matches,
            &mut mnum,
        );

        self.zero_chain_tail(smaller_ptr, larger_ptr, smaller_dummy, larger_dummy);

        self.next_to_update = match_end_idx
            .saturating_sub(8)
            .max(WINDOW_START_INDEX as u32) as usize;
        (matches, mnum)
    }

    /// Mirrors C `ZSTD_btGetAllMatches_internal` (noDict). `i_limit` is the
    /// data-relative buffer end (`iend` in C).
    /// Mirrors C `ZSTD_btGetAllMatches_internal` (noDict). `i_limit` is the
    /// data-relative buffer end (`iend` in C); `data` is the window slice
    /// (frame-relative positions).
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors ZSTD_btGetAllMatches_internal argument set"
    )]
    pub(crate) fn get_all_matches(
        &mut self,
        data: &[u8],
        ip_idx: usize,
        i_limit: usize,
        rep: [u32; REP_NUM as usize],
        ll0: u32,
        length_to_beat: u32,
        mls: u32,
    ) -> Vec<FoundMatch> {
        let curr = ip_idx + WINDOW_START_INDEX + self.base_shift;
        if curr < self.next_to_update {
            return Vec::new(); // skipped area
        }
        self.update_tree(data, ip_idx, i_limit, mls);
        let (matches, _mnum) = self.insert_bt_and_get_all_matches(
            data,
            ip_idx,
            i_limit,
            rep,
            ll0,
            length_to_beat,
            mls,
        );
        matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::parity_fixtures::fill_deterministic;
    use crate::parameters::Strategy;

    /// Block size used by the W17 fixture (128 KiB).
    const BLOCK_BYTES: usize = 131_072;

    const FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/btopt/btopt-w17.txt"
    ));

    struct ExpectedBlock {
        pos: usize,
        ll0: u32,
        rep: [u32; REP_NUM as usize],
        length_to_beat: u32,
        matches: Vec<(u32, u32)>,
        next_to_update: usize,
    }

    fn fixture_params() -> CParams {
        CParams {
            window_log: 17,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: Strategy::BtOpt,
        }
    }

    fn parse_fixture() -> Vec<ExpectedBlock> {
        let mut blocks = Vec::new();
        let mut current: Option<ExpectedBlock> = None;
        for raw in FIXTURE.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("pos=") {
                if let Some(prev) = current.take() {
                    blocks.push(prev);
                }
                current = Some(ExpectedBlock {
                    pos: rest.parse().expect("fixture pos parses"),
                    ll0: 0,
                    rep: [1, 4, 8],
                    length_to_beat: 4,
                    matches: Vec::new(),
                    next_to_update: 0,
                });
                continue;
            }
            let Some(ref mut blk) = current.as_mut() else {
                continue;
            };
            if let Some(rest) = line.strip_prefix("ll0=") {
                blk.ll0 = rest.parse().expect("fixture ll0 parses");
            } else if let Some(rest) = line.strip_prefix("rep=") {
                let parts: Vec<&str> = rest.split(',').collect();
                assert_eq!(parts.len(), 3, "fixture rep has 3 values");
                for (i, parts_i) in parts.into_iter().enumerate() {
                    blk.rep[i] = parts_i.parse().expect("fixture rep value parses");
                }
            } else if let Some(rest) = line.strip_prefix("len=") {
                blk.length_to_beat = rest.parse().expect("fixture lengthToBeat parses");
            } else if let Some(rest) = line.strip_prefix("match off=") {
                let mut parts = rest.split(" len=");
                let off: u32 = parts
                    .next()
                    .expect("fixture match off")
                    .parse()
                    .expect("parse");
                let len: u32 = parts
                    .next()
                    .expect("fixture match len")
                    .parse()
                    .expect("parse");
                blk.matches.push((off, len));
            } else if let Some(rest) = line.strip_prefix("nextToUpdate_after=") {
                blk.next_to_update = rest.parse().expect("fixture nextToUpdate parses");
            }
        }
        if let Some(last) = current.take() {
            blocks.push(last);
        }
        blocks
    }

    #[test]
    fn btopt_finder_matches_c_fixture() {
        let data = fill_deterministic(BLOCK_BYTES);
        let expected = parse_fixture();
        assert!(expected.len() >= 30, "fixture has enough positions");

        let params = fixture_params();
        let mut finder = BtOptFinder::new(&params);
        // minMatch == 5 => mls = BOUNDED(3, 5, 6) = 5
        let mls = 5u32;

        for (i, blk) in expected.iter().enumerate() {
            let matches = finder.get_all_matches(
                &data,
                blk.pos,
                BLOCK_BYTES,
                blk.rep,
                blk.ll0,
                blk.length_to_beat,
                mls,
            );
            assert_eq!(
                matches.len(),
                blk.matches.len(),
                "pos={} match count",
                blk.pos
            );
            for (j, m) in matches.iter().enumerate() {
                let (e_off, e_len) = blk.matches[j];
                assert_eq!(m.off, e_off, "pos={} match {} off", blk.pos, j);
                assert_eq!(m.len, e_len, "pos={} match {} len", blk.pos, j);
            }
            assert_eq!(
                finder.next_to_update_data_relative(),
                blk.next_to_update,
                "pos={} next_to_update (step {})",
                blk.pos,
                i
            );
        }
    }
}
