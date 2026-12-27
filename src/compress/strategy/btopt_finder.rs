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

use crate::common::{REP_START_LEN, RepStartType, count_match, offset_to_offbase, read_ne32};
use crate::compress::hash_table::hash_ptr;
use crate::compress::params::MinMatch::MinMatch3;
use crate::compress::params::{CParams, MinMatch};
use crate::compress::strategy::btopt_price::Match;

/// Mirrors `ZSTD_WINDOW_START_INDEX` (2).
const WINDOW_START_INDEX: usize = 2;

/// Mirrors `ZSTD_OPT_NUM` (1 << 12).
const ZSTD_OPT_NUM: usize = 1 << 12;

/// Mirrors `ZSTD_readMINMATCH(memPtr, 4)` (minMatch == 4 for mls != 3).
fn read_min_match(data: &[u8], index: usize, min_match: u8) -> u32 {
    let t = read_ne32(data, index);
    match min_match {
        3 => cfg_select! {
            target_endian = "little" => { t << 8 },
            target_endian = "big" => { t >> 8 },
        },
        _ => t,
    }
}

/// Mirrors `ZSTD_getLowestMatchIndex` (noDict, loadedDictEnd == 0).
const fn get_lowest_match_index(curr_c: usize, low_limit: usize, window_log: u8) -> usize {
    let max_distance = 1usize << window_log;
    if curr_c - low_limit > max_distance {
        curr_c - max_distance
    } else {
        low_limit
    }
}

/// State shared between tree insertion and search (noDict). Tables are
/// owned by the frame-persistent shared state and reused across blocks; the
/// data slice is passed per call so the finder can persist across blocks of a
/// frame (frame-relative positions).
pub(crate) struct BtOptFinder {
    hash_log: u8,
    chain_log: u8,
    window_log: u8,
    search_log: u8,
    target_length: u32,
    min_match: MinMatch,
    hash_table: Vec<u32>,
    chain_table: Vec<u32>,
    hash_log3: u8,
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
    /// Separate CDict finder for the attachDict path (dictMatchState).
    pub(crate) dict_finder: Option<Box<BtOptFinder>>,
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

/// Caller's tracking state for `tree_byte_step`: mutable references to the
/// `common_*`/`*_ptr`/`*_dummy` variables and the current match index.
struct Tracking<'a> {
    common_smaller: &'a mut usize,
    common_larger: &'a mut usize,
    smaller_ptr: &'a mut usize,
    larger_ptr: &'a mut usize,
    smaller_dummy: &'a mut bool,
    larger_dummy: &'a mut bool,
    match_index: &'a mut usize,
}

/// Outcome of `tree_byte_step` applied to the caller's tracking state:
/// `Smaller`/`Larger` continue (the caller re-reads the advanced pointers
/// from `ctx` and the new match index), `Break(true/false)` sets the dummy
/// flag and breaks the loop. Returns `Some(true)` for the smaller-dummy
/// break, `Some(false)` for the larger-dummy break, `None` to continue.
fn step_and_track(
    chain_table: &mut [u32],
    ctx: &mut StepContext<'_>,
    tracking: &mut Tracking<'_>,
) -> Option<bool> {
    let match_length = ctx.match_length;
    match tree_byte_step(chain_table, ctx) {
        ByteStep::Smaller { match_index: mi } => {
            *tracking.common_smaller = match_length;
            *tracking.smaller_ptr = ctx.smaller_ptr;
            *tracking.match_index = mi;
            None
        }
        ByteStep::Larger { match_index: mi } => {
            *tracking.common_larger = match_length;
            *tracking.larger_ptr = ctx.larger_ptr;
            *tracking.match_index = mi;
            None
        }
        ByteStep::Break(true) => {
            *tracking.smaller_dummy = true;
            Some(true)
        }
        ByteStep::Break(false) => {
            *tracking.larger_dummy = true;
            Some(false)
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

/// Bundled context for the `insert_bt_and_get_all_matches` pass: shared
/// match-finder state (`data`/`ip_idx`/`i_limit`/`rep`/`ll0`/`length_to_beat`/
/// `mls`) plus everything the repcode check, HC3 match and BT-chain walk
/// phases mutate in place.
pub(crate) struct MatchSearchCtx<'a> {
    data: &'a [u8],
    ip_idx: usize,
    i_limit: usize,
    rep: [u32; REP_START_LEN as usize],
    ll0: u32,
    length_to_beat: u32,
    mls: MinMatch,
    curr: usize,
    bt_mask: usize,
    bt_low: usize,
    window_low: usize,
    match_low: usize,
    min_match: u8,
    sufficient_len: usize,
    nb_compares: usize,
    match_index: usize,
    match_end_idx: u32,
    common_smaller: usize,
    common_larger: usize,
    smaller_ptr: usize,
    larger_ptr: usize,
    smaller_dummy: bool,
    larger_dummy: bool,
    best_length: usize,
    matches: &'a mut Vec<Match>,
    mnum: usize,
    prefix_len: usize,
    dict_limit: usize,
    dict_active: bool,
}

/// Inputs to construct a [`MatchSearchCtx`]: the frame slice and position/
/// search parameters plus the scratch `matches` vector to fill.
pub(crate) struct MatchSearchInput<'a> {
    pub data: &'a [u8],
    pub ip_idx: usize,
    pub i_limit: usize,
    pub rep: RepStartType,
    pub ll0: u32,
    pub length_to_beat: u32,
    pub mls: MinMatch,
    pub matches: &'a mut Vec<Match>,
    pub prefix_len: usize,
}

impl<'a> MatchSearchCtx<'a> {
    pub(crate) const fn new(input: MatchSearchInput<'a>) -> Self {
        let MatchSearchInput {
            data,
            ip_idx,
            i_limit,
            rep,
            ll0,
            length_to_beat,
            mls,
            matches,
            prefix_len,
        } = input;
        Self {
            data,
            ip_idx,
            i_limit,
            rep,
            ll0,
            length_to_beat,
            mls,
            prefix_len,
            dict_limit: WINDOW_START_INDEX,
            dict_active: false,
            curr: 0,
            bt_mask: 0,
            bt_low: 0,
            window_low: 0,
            match_low: 0,
            min_match: 0,
            sufficient_len: 0,
            nb_compares: 0,
            match_index: 0,
            match_end_idx: 0,
            common_smaller: 0,
            common_larger: 0,
            smaller_ptr: 0,
            larger_ptr: 0,
            smaller_dummy: false,
            larger_dummy: false,
            best_length: 0,
            matches,
            mnum: 0,
        }
    }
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
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        {
            chain_table[ctx.smaller_ptr] = ctx.match_index as u32;
        }
        if ctx.match_index <= ctx.bt_low {
            ByteStep::Break(true)
        } else {
            ctx.smaller_ptr = ctx.next_ptr + 1;
            let match_index = chain_table[ctx.next_ptr + 1] as usize;
            ByteStep::Smaller { match_index }
        }
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        {
            chain_table[ctx.larger_ptr] = ctx.match_index as u32;
        }
        if ctx.match_index <= ctx.bt_low {
            ByteStep::Break(false)
        } else {
            ctx.larger_ptr = ctx.next_ptr;
            let match_index = chain_table[ctx.next_ptr] as usize;
            ByteStep::Larger { match_index }
        }
    }
}

impl BtOptFinder {
    pub(crate) fn new(params: &CParams) -> Self {
        // C reference: hashLog3 = min(17, windowLog) when minMatch == 3 (CCtx path)
        let hash_log3 = if params.min_match == MinMatch3 {
            params.window_log.get().min(17)
        } else {
            0
        };
        Self {
            hash_log: params.hash_log.get(),
            chain_log: params.chain_log.get(),
            window_log: params.window_log.get(),
            search_log: params.search_log.get(),
            target_length: params.target_length,
            min_match: params.min_match,
            hash_table: vec![0; 1usize << params.hash_log.get()],
            chain_table: vec![0; 1usize << params.chain_log.get()],
            hash_log3,
            hash_table3: if hash_log3 > 0 {
                vec![0; 1usize << hash_log3]
            } else {
                Vec::new()
            },
            next_to_update: WINDOW_START_INDEX,
            next_to_update3: WINDOW_START_INDEX,
            window_low_limit: WINDOW_START_INDEX,
            base_shift: 0,
            dict_finder: None,
        }
    }

    pub(crate) const fn base_shift(&self) -> usize {
        self.base_shift
    }

    pub(crate) fn min_match_clamp(&self) -> MinMatch {
        self.min_match.clamp(MinMatch3, MinMatch::MinMatch6)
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
        mls: MinMatch,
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
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        let mut match_end_idx = pos_c as u32 + 8 + 1;
        let mut best_length = 8usize;
        let mut nb_compares = 1usize << self.search_log;

        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        {
            self.hash_table[h] = pos_c as u32;
        }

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
                if match_length > (match_end_idx as usize).saturating_sub(match_index) {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                    )]
                    {
                        match_end_idx = match_index as u32 + match_length as u32;
                    }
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
                &mut Tracking {
                    common_smaller: &mut common_smaller,
                    common_larger: &mut common_larger,
                    smaller_ptr: &mut smaller_ptr,
                    larger_ptr: &mut larger_ptr,
                    smaller_dummy: &mut smaller_dummy,
                    larger_dummy: &mut larger_dummy,
                    match_index: &mut match_index,
                },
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
        let forward = (match_end_idx as usize).saturating_sub(pos_c + 8);
        forward.max(positions)
    }

    /// Mirrors C `ZSTD_updateTree_internal` (noDict). Fills the tree up to
    /// (not including) `target` (data-relative).
    pub(crate) fn update_tree(
        &mut self,
        data: &[u8],
        target: usize,
        i_limit: usize,
        mls: MinMatch,
    ) {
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
    fn repcode_check(&self, ctx: &mut MatchSearchCtx<'_>) -> bool {
        let last_r = REP_START_LEN as usize + ctx.ll0 as usize;
        let mut rep_code = ctx.ll0 as usize;
        while rep_code < last_r {
            let rep_offset = if rep_code == REP_START_LEN as usize {
                ctx.rep[0].saturating_sub(1)
            } else {
                ctx.rep[rep_code]
            };
            let rep_index = ctx.curr.saturating_sub(rep_offset as usize);
            // intentional unsigned semantics: repOffset-1 < curr-dictLimit
            let rep_len = if (rep_offset.wrapping_sub(1) as usize)
                < ctx
                    .curr
                    .saturating_sub(WINDOW_START_INDEX + self.base_shift)
                && rep_index >= ctx.window_low
                && read_min_match(ctx.data, ctx.ip_idx, ctx.min_match)
                    == read_min_match(
                        ctx.data,
                        ctx.ip_idx.saturating_sub(rep_offset as usize),
                        ctx.min_match,
                    ) {
                count_match(
                    ctx.data,
                    ctx.ip_idx + ctx.min_match as usize,
                    ctx.ip_idx + ctx.min_match as usize - rep_offset as usize,
                    ctx.i_limit,
                ) + ctx.min_match as usize
            } else if ctx.dict_active
                && rep_index < ctx.dict_limit
                && rep_index >= WINDOW_START_INDEX + self.base_shift
                && rep_index <= ctx.dict_limit.saturating_sub(4)
                && read_min_match(ctx.data, ctx.ip_idx, ctx.min_match)
                    == read_min_match(
                        ctx.data,
                        rep_index.saturating_sub(WINDOW_START_INDEX + self.base_shift),
                        ctx.min_match,
                    )
            {
                // dictMatchState repcode: match in the dictionary.
                count_match(
                    ctx.data,
                    ctx.ip_idx + ctx.min_match as usize,
                    rep_index.saturating_sub(WINDOW_START_INDEX + self.base_shift)
                        + ctx.min_match as usize,
                    ctx.i_limit,
                ) + ctx.min_match as usize
            } else {
                0 // noDict: the else branch leaves rep_len = 0
            };
            if rep_len > ctx.best_length {
                ctx.best_length = rep_len;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                )]
                ctx.matches.push(Match {
                    off: (rep_code - ctx.ll0 as usize + 1) as u32,
                    len: rep_len as u32,
                });
                ctx.mnum += 1;
                if rep_len > ctx.sufficient_len || ctx.ip_idx + rep_len == ctx.i_limit {
                    return true;
                }
            }
            rep_code += 1;
        }
        false
    }

    /// HC3 match finder (mls == 3) phase. Returns `true` on early return.
    fn hc3_match(&mut self, ctx: &mut MatchSearchCtx<'_>) -> bool {
        if ctx.mls != MinMatch3 || ctx.best_length >= 3 {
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
        while idx < ctx.curr {
            let h3 = hash_ptr(
                &ctx.data[idx - WINDOW_START_INDEX - self.base_shift..],
                self.hash_log3,
                MinMatch3,
            ) as usize;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "block positions and lens are < 2^24 (128 KiB blocks)"
            )]
            {
                self.hash_table3[h3] = idx as u32;
            }
            idx += 1;
        }
        self.next_to_update3 = ctx.curr;
        let h3 = hash_ptr(&ctx.data[ctx.ip_idx..], self.hash_log3, MinMatch3) as usize;
        let match_index3 = self.hash_table3[h3] as usize;
        if match_index3 >= ctx.match_low && ctx.curr - match_index3 < (1 << 18) {
            let match_idx = match_index3 - WINDOW_START_INDEX - self.base_shift;
            let mlen = count_match(ctx.data, ctx.ip_idx, match_idx, ctx.i_limit);
            if mlen >= 3 {
                ctx.best_length = mlen;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                )]
                ctx.matches.push(Match {
                    off: offset_to_offbase((ctx.curr - match_index3) as u32),
                    len: mlen as u32,
                });
                ctx.mnum = 1;
                if mlen > ctx.sufficient_len || ctx.ip_idx + mlen == ctx.i_limit {
                    // skip insertion
                    self.next_to_update = ctx.curr + 1;
                    return true;
                }
            }
        }
        false
    }

    /// BT-chain walk: iterates the candidate tree updating matches.
    /// Returns the remaining `nbCompares` (0 when a match exceeds
    /// `ZSTD_OPT_NUM`, so the dict search is skipped as in C).
    fn bt_chain_walk(&mut self, ctx: &mut MatchSearchCtx<'_>) -> usize {
        let mut nb_compares = ctx.nb_compares;
        while nb_compares > 0 && ctx.match_index >= ctx.match_low {
            nb_compares -= 1;
            let next_ptr = 2 * (ctx.match_index & ctx.bt_mask);
            let mut match_length = ctx.common_smaller.min(ctx.common_larger);
            let match_idx = ctx.match_index - WINDOW_START_INDEX - self.base_shift;
            match_length += count_match(
                ctx.data,
                ctx.ip_idx + match_length,
                match_idx + match_length,
                ctx.i_limit,
            );

            if match_length > ctx.best_length {
                if match_length > (ctx.match_end_idx as usize).saturating_sub(ctx.match_index) {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                    )]
                    {
                        ctx.match_end_idx = ctx.match_index as u32 + match_length as u32;
                    }
                }
                ctx.best_length = match_length;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                )]
                ctx.matches.push(Match {
                    off: offset_to_offbase((ctx.curr - ctx.match_index) as u32),
                    len: match_length as u32,
                });
                ctx.mnum += 1;
                if match_length > ZSTD_OPT_NUM {
                    return 0;
                }
                if ctx.ip_idx + match_length == ctx.i_limit {
                    break;
                }
            }

            let mut step_ctx = StepContext {
                data: ctx.data,
                ip_idx: ctx.ip_idx,
                match_idx,
                match_index: ctx.match_index,
                match_length,
                next_ptr,
                bt_low: ctx.bt_low,
                smaller_ptr: ctx.smaller_ptr,
                larger_ptr: ctx.larger_ptr,
            };
            let mut tracking = Tracking {
                common_smaller: &mut ctx.common_smaller,
                common_larger: &mut ctx.common_larger,
                smaller_ptr: &mut ctx.smaller_ptr,
                larger_ptr: &mut ctx.larger_ptr,
                smaller_dummy: &mut ctx.smaller_dummy,
                larger_dummy: &mut ctx.larger_dummy,
                match_index: &mut ctx.match_index,
            };
            if step_and_track(&mut self.chain_table, &mut step_ctx, &mut tracking).is_some() {
                break;
            }
        }
        nb_compares
    }

    /// Mirrors C `ZSTD_insertBtAndGetAllMatches` (noDict, mls != 3). `ip_idx`
    /// is the data index being searched; `i_limit` is the data-relative buffer
    /// end. Returns the found matches (off = offBase, len in bytes); may early
    /// return without updating `next_to_update`.
    fn insert_bt_and_get_all_matches(&mut self, ctx: &mut MatchSearchCtx<'_>) {
        ctx.bt_mask = self.bt_mask();
        ctx.curr = ctx.ip_idx + WINDOW_START_INDEX + self.base_shift;
        ctx.min_match = if ctx.mls == MinMatch3 { 3 } else { 4 };
        ctx.sufficient_len = (self.target_length as usize).min(ZSTD_OPT_NUM - 1);
        let h = hash_ptr(&ctx.data[ctx.ip_idx..], self.hash_log, ctx.mls) as usize;
        ctx.match_index = self.hash_table[h] as usize;
        ctx.bt_low = ctx.curr.saturating_sub(ctx.bt_mask);
        ctx.window_low = get_lowest_match_index(ctx.curr, self.window_low_limit, self.window_log);
        ctx.match_low = ctx.window_low.max(1);
        ctx.smaller_ptr = 2 * (ctx.curr & ctx.bt_mask);
        ctx.larger_ptr = ctx.smaller_ptr + 1;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        {
            ctx.match_end_idx = ctx.curr as u32 + 8 + 1;
        }
        ctx.mnum = 0;
        ctx.nb_compares = 1usize << self.search_log;
        ctx.common_smaller = 0;
        ctx.common_larger = 0;
        ctx.best_length = ctx.length_to_beat.saturating_sub(1) as usize;
        ctx.matches.clear();
        ctx.smaller_dummy = false;
        ctx.larger_dummy = false;

        if self.repcode_check(ctx) {
            return;
        }

        if self.hc3_match(ctx) {
            return;
        }

        // hashTable[h] = curr (Update Hash Table)
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        {
            self.hash_table[h] = ctx.curr as u32;
        }

        let remaining = self.bt_chain_walk(ctx);

        self.zero_chain_tail(
            ctx.smaller_ptr,
            ctx.larger_ptr,
            ctx.smaller_dummy,
            ctx.larger_dummy,
        );

        if ctx.dict_active && remaining > 0 {
            self.dict_chain_walk(ctx, remaining);
        }

        self.next_to_update = (ctx.match_end_idx as usize)
            .saturating_sub(8)
            .max(WINDOW_START_INDEX);
    }

    /// Second search over the CDict finder tables (C `dictMatchState`
    /// block in `ZSTD_insertBtAndGetAllMatches`). Appends dict matches
    /// after the main walk when `nbCompares` remains.
    fn dict_chain_walk(&mut self, ctx: &mut MatchSearchCtx<'_>, mut nb_compares: usize) {
        let Some(dict) = self.dict_finder.as_ref() else {
            return;
        };
        let dms_high_limit = ctx.prefix_len + WINDOW_START_INDEX + self.base_shift;
        let dms_low_limit = WINDOW_START_INDEX;
        let dms_index_delta = ctx.window_low.saturating_sub(dms_high_limit);
        let dms_bt_mask = (1usize << (dict.chain_log - 1)) - 1;
        let dms_bt_low = if dms_bt_mask < dms_high_limit - dms_low_limit {
            dms_high_limit - dms_bt_mask
        } else {
            dms_low_limit
        };
        let h = hash_ptr(&ctx.data[ctx.ip_idx..], dict.hash_log, ctx.mls) as usize;
        let mut dict_match_index = dict.hash_table[h] as usize;
        ctx.common_smaller = 0;
        ctx.common_larger = 0;
        while nb_compares > 0 && dict_match_index > dms_low_limit {
            nb_compares -= 1;
            let next_ptr = 2 * (dict_match_index & dms_bt_mask);
            let mut match_length = ctx.common_smaller.min(ctx.common_larger);
            let match_idx = dict_match_index - WINDOW_START_INDEX - self.base_shift;
            match_length += count_match(
                ctx.data,
                ctx.ip_idx + match_length,
                match_idx + match_length,
                ctx.i_limit,
            );
            if match_length > ctx.best_length {
                if match_length
                    > (ctx.match_end_idx as usize)
                        .saturating_sub(dict_match_index + dms_index_delta)
                {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                    )]
                    {
                        ctx.match_end_idx =
                            (dict_match_index + dms_index_delta) as u32 + match_length as u32;
                    }
                }
                ctx.best_length = match_length;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                )]
                ctx.matches.push(Match {
                    off: offset_to_offbase(
                        (ctx.curr - (dict_match_index + dms_index_delta)) as u32,
                    ),
                    len: match_length as u32,
                });
                ctx.mnum += 1;
                if match_length > ZSTD_OPT_NUM || ctx.ip_idx + match_length == ctx.i_limit {
                    break;
                }
            }
            if dict_match_index <= dms_bt_low {
                break;
            }
            if ctx.data.get(match_idx + match_length).copied().unwrap_or(0)
                < ctx
                    .data
                    .get(ctx.ip_idx + match_length)
                    .copied()
                    .unwrap_or(0)
            {
                ctx.common_smaller = match_length;
                dict_match_index = dict.chain_table[next_ptr + 1] as usize;
            } else {
                ctx.common_larger = match_length;
                dict_match_index = dict.chain_table[next_ptr] as usize;
            }
        }
    }

    /// Mirrors C `ZSTD_btGetAllMatches_internal` (noDict). `i_limit` is the
    /// data-relative buffer end (`iend` in C); `data` is the window slice
    /// (frame-relative positions).
    pub(crate) fn get_all_matches(&mut self, ctx: &mut MatchSearchCtx<'_>) {
        ctx.curr = ctx.ip_idx + WINDOW_START_INDEX + self.base_shift;
        ctx.dict_active = self.dict_finder.is_some()
            && ctx.i_limit <= ctx.prefix_len + (1usize << self.window_log);
        ctx.dict_limit = if ctx.dict_active {
            ctx.prefix_len + WINDOW_START_INDEX + self.base_shift
        } else {
            WINDOW_START_INDEX + self.base_shift
        };
        if ctx.curr < self.next_to_update {
            ctx.matches.clear(); // skipped area
            return;
        }
        self.update_tree(ctx.data, ctx.ip_idx, ctx.i_limit, ctx.mls);
        self.insert_bt_and_get_all_matches(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::REP_START;
    use crate::compress::params::MinMatch::MinMatch5;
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
        rep: RepStartType,
        length_to_beat: u32,
        matches: Vec<(u32, u32)>,
        next_to_update: usize,
    }

    const fn fixture_params() -> CParams {
        CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::BtOpt)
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
                    rep: REP_START,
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
        let mls = MinMatch5;

        for (i, blk) in expected.iter().enumerate() {
            let mut matches = Vec::new();
            let mut ctx = MatchSearchCtx::new(MatchSearchInput {
                data: &data,
                ip_idx: blk.pos,
                i_limit: BLOCK_BYTES,
                rep: blk.rep,
                ll0: blk.ll0,
                length_to_beat: blk.length_to_beat,
                mls,
                matches: &mut matches,
                prefix_len: 0,
            });
            finder.get_all_matches(&mut ctx);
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
