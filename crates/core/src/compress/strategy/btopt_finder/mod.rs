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
use crate::compress::consts::{WINDOW_START_INDEX, ZSTD_OPT_NUM};
use crate::compress::hash_table::hash_ptr;
use crate::compress::params::MinMatch::MinMatch3;
use crate::compress::params::{CParams, MinMatch};
use crate::compress::strategy::btopt_price::Match;
use crate::error::Error;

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
const fn get_lowest_match_index(curr_c: u32, low_limit: u32, window_log: u8) -> u32 {
    let max_distance = 1u32 << window_log;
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
    next_to_update: u32,  // C referential: data index + WINDOW_START_INDEX
    next_to_update3: u32, // C referential, HC3 table fill cursor
    /// Window low limit (C referential: content index + `WINDOW_START_INDEX` + `base_shift`),
    /// monotonically raised per block (C `window->lowLimit`).
    window_low_limit: u32,
    /// Window base shift accumulated via `ZSTD_initStats_ultra` (C
    /// `window->base -= srcSize`). All C-referential values in this finder
    /// (table entries, `next_to_update`, `window_low_limit`) include this
    /// cumulative offset; tree entries from before the shift are stale but
    /// filtered by `window_low_limit` (mirrors "forget the history").
    base_shift: u32,
    /// Separate `CDict` finder for the attachDict path (dictMatchState).
    pub(crate) dict_finder: Option<Box<Self>>,
}

/// Per-iteration state for the byte-comparison step shared by the two
/// binary-tree search loops.
struct StepContext<'a> {
    data: &'a [u8],
    ip_idx: usize,
    match_idx: u32,
    match_index: u32,
    match_length: usize,
    next_ptr: u32,
    bt_low: u32,
    smaller_ptr: u32,
    larger_ptr: u32,
}

/// Caller's tracking state for `tree_byte_step`: mutable references to the
/// `common_*`/`*_ptr`/`*_dummy` variables and the current match index.
struct Tracking<'a> {
    common_smaller: &'a mut usize,
    common_larger: &'a mut usize,
    smaller_ptr: &'a mut u32,
    larger_ptr: &'a mut u32,
    smaller_dummy: &'a mut bool,
    larger_dummy: &'a mut bool,
    match_index: &'a mut u32,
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
        match_index: u32,
    },
    Larger {
        match_index: u32,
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
    curr: u32,
    bt_mask: u32,
    bt_low: u32,
    window_low: u32,
    match_low: u32,
    min_match: u8,
    sufficient_len: usize,
    nb_compares: usize,
    match_index: u32,
    match_end_idx: u32,
    common_smaller: usize,
    common_larger: usize,
    smaller_ptr: u32,
    larger_ptr: u32,
    smaller_dummy: bool,
    larger_dummy: bool,
    best_length: usize,
    matches: &'a mut Vec<Match>,
    mnum: usize,
    prefix_len: u32,
    dict_limit: u32,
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
    pub(crate) fn new(input: MatchSearchInput<'a>) -> Result<Self, Error> {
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
        Ok(Self {
            data,
            ip_idx,
            i_limit,
            rep,
            ll0,
            length_to_beat,
            mls,
            prefix_len: u32::try_from(prefix_len).map_err(|_| Error::InvalidBlock)?,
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
        })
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
        .get(ctx.match_idx as usize + ctx.match_length)
        .copied()
        .unwrap_or(0);
    if byte_match < byte_ip {
        chain_table[ctx.smaller_ptr as usize] = ctx.match_index;
        if ctx.match_index <= ctx.bt_low {
            ByteStep::Break(true)
        } else {
            ctx.smaller_ptr = ctx.next_ptr + 1;
            let match_index = chain_table[(ctx.next_ptr + 1) as usize];
            ByteStep::Smaller { match_index }
        }
    } else {
        chain_table[ctx.larger_ptr as usize] = ctx.match_index;
        if ctx.match_index <= ctx.bt_low {
            ByteStep::Break(false)
        } else {
            ctx.larger_ptr = ctx.next_ptr;
            let match_index = chain_table[ctx.next_ptr as usize];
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

    pub(crate) const fn base_shift(&self) -> u32 {
        self.base_shift
    }

    pub(crate) fn min_match_clamp(&self) -> MinMatch {
        self.min_match.clamp(MinMatch3, MinMatch::MinMatch6)
    }

    /// Mirrors the four `ZSTD_initStats_ultra` window mutations for a seed pass
    /// over `src_size` bytes (`window->base -= srcSize`; `dictLimit += srcSize`;
    /// `lowLimit = dictLimit`; `nextToUpdate = dictLimit`). Entropy stats and the
    /// finder history are kept; the seed pass's own sequence store is discarded.
    pub(crate) fn apply_init_stats_mutations(&mut self, src_size: usize) -> Result<(), Error> {
        let src_size_u32 = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
        self.base_shift += src_size_u32;
        let limit = WINDOW_START_INDEX + src_size_u32;
        self.window_low_limit = limit;
        self.next_to_update = limit;
        self.next_to_update3 = limit;
        Ok(())
    }

    /// C referential next tree position to insert (data index + `WINDOW_START_INDEX`).
    pub(crate) const fn next_to_update(&self) -> u32 {
        self.next_to_update
    }

    /// Data-relative next tree position to insert (0 = first byte).
    #[cfg(test)]
    pub(crate) const fn next_to_update_data_relative(&self) -> u32 {
        self.next_to_update.saturating_sub(WINDOW_START_INDEX)
    }

    /// Mirrors the C dict-load path's final `ms->nextToUpdate = (iend - base)`.
    pub(crate) const fn set_next_to_update_c_referential(&mut self, value: u32) {
        self.next_to_update = value;
        self.next_to_update3 = value;
    }

    pub(crate) const fn set_window_low_limit(&mut self, value: u32) {
        self.window_low_limit = value;
    }

    const fn bt_mask(&self) -> u32 {
        (1u32 << (self.chain_log - 1)) - 1
    }

    /// Writes 0 into the trailing smaller/larger chain slots that were not
    /// marked as dummy (mirrors the `if (!smallerDummy) chainTable[smallerPtr] = 0` pair).
    fn zero_chain_tail(
        &mut self,
        smaller_ptr: u32,
        larger_ptr: u32,
        smaller_dummy: bool,
        larger_dummy: bool,
    ) {
        if !smaller_dummy {
            self.chain_table[smaller_ptr as usize] = 0;
        }
        if !larger_dummy {
            self.chain_table[larger_ptr as usize] = 0;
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
        pos_c: u32,
        target_c: u32,
        i_limit: usize,
        mls: MinMatch,
    ) -> Result<u32, Error> {
        let bt_mask = self.bt_mask();
        let bt_low = pos_c.saturating_sub(bt_mask);
        let data_idx = pos_c - WINDOW_START_INDEX - self.base_shift;
        let h = hash_ptr(&data[data_idx as usize..], self.hash_log, mls) as usize;
        let mut match_index = self.hash_table[h];
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;
        // windowLow is based on target (fill-to-target requirement)
        let window_low = get_lowest_match_index(target_c, self.window_low_limit, self.window_log);
        // C referential: curr+8+1
        let mut match_end_idx = pos_c + 8 + 1;
        let mut best_length = 8usize;
        let mut nb_compares = 1usize << self.search_log;

        self.hash_table[h] = pos_c;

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
                data_idx as usize + match_length,
                match_idx as usize + match_length,
                i_limit,
            );

            if match_length > best_length {
                best_length = match_length;
                if match_length > (match_end_idx as usize).saturating_sub(match_index as usize) {
                    match_end_idx = match_index
                        + u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?;
                }
            }

            if data_idx as usize + match_length == i_limit {
                break;
            }

            let mut ctx = StepContext {
                data,
                ip_idx: data_idx as usize,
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
        let forward = match_end_idx.saturating_sub(pos_c + 8);
        Ok(forward.max(u32::try_from(positions).map_err(|_| Error::InvalidBlock)?))
    }

    /// Mirrors C `ZSTD_updateTree_internal` (noDict). Fills the tree up to
    /// (not including) `target` (data-relative).
    pub(crate) fn update_tree(
        &mut self,
        data: &[u8],
        target: u32,
        i_limit: usize,
        mls: MinMatch,
    ) -> Result<(), Error> {
        let target_c = target + WINDOW_START_INDEX + self.base_shift;
        let mut idx = self.next_to_update;
        while idx < target_c {
            let forward = self.insert_bt1(data, idx, target_c, i_limit, mls)?;
            idx += forward.max(1);
        }
        self.next_to_update = target_c;
        Ok(())
    }

    /// repcode check first phase: pushes repcode matches into `matches`.
    /// Returns `true` when an early return is required by C (sufficient length
    /// or match reaching `i_limit`); otherwise `false`.
    fn repcode_check(&self, ctx: &mut MatchSearchCtx<'_>) -> Result<bool, Error> {
        let last_r = REP_START_LEN as usize + ctx.ll0 as usize;
        let mut rep_code = ctx.ll0 as usize;
        while rep_code < last_r {
            let rep_offset = if rep_code == REP_START_LEN as usize {
                ctx.rep[0].saturating_sub(1)
            } else {
                ctx.rep[rep_code]
            };
            let rep_index = ctx.curr.saturating_sub(rep_offset);
            // intentional unsigned semantics: repOffset-1 < curr-dictLimit
            let rep_len = if (rep_offset.wrapping_sub(1) as usize)
                < ctx
                    .curr
                    .saturating_sub(WINDOW_START_INDEX + self.base_shift) as usize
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
                        rep_index.saturating_sub(WINDOW_START_INDEX + self.base_shift) as usize,
                        ctx.min_match,
                    )
            {
                // dictMatchState repcode: match in the dictionary.
                count_match(
                    ctx.data,
                    ctx.ip_idx + ctx.min_match as usize,
                    rep_index.saturating_sub(WINDOW_START_INDEX + self.base_shift) as usize
                        + ctx.min_match as usize,
                    ctx.i_limit,
                ) + ctx.min_match as usize
            } else {
                0 // noDict: the else branch leaves rep_len = 0
            };
            if rep_len > ctx.best_length {
                ctx.best_length = rep_len;
                ctx.matches.push(Match {
                    off: u32::try_from(rep_code - ctx.ll0 as usize + 1)
                        .map_err(|_| Error::InvalidBlock)?,
                    len: u32::try_from(rep_len).map_err(|_| Error::InvalidBlock)?,
                });
                ctx.mnum += 1;
                if rep_len > ctx.sufficient_len || ctx.ip_idx + rep_len == ctx.i_limit {
                    return Ok(true);
                }
            }
            rep_code += 1;
        }
        Ok(false)
    }

    /// HC3 match finder (mls == 3) phase. Returns `true` on early return.
    fn hc3_match(&mut self, ctx: &mut MatchSearchCtx<'_>) -> Result<bool, Error> {
        if ctx.mls != MinMatch3 || ctx.best_length >= 3 {
            return Ok(false);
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
                &ctx.data[(idx - WINDOW_START_INDEX - self.base_shift) as usize..],
                self.hash_log3,
                MinMatch3,
            ) as usize;
            self.hash_table3[h3] = idx;
            idx += 1;
        }
        self.next_to_update3 = ctx.curr;
        let h3 = hash_ptr(&ctx.data[ctx.ip_idx..], self.hash_log3, MinMatch3) as usize;
        let match_index3 = self.hash_table3[h3];
        if match_index3 >= ctx.match_low && ctx.curr - match_index3 < (1u32 << 18) {
            let match_idx = match_index3 - WINDOW_START_INDEX - self.base_shift;
            let mlen = count_match(ctx.data, ctx.ip_idx, match_idx as usize, ctx.i_limit);
            if mlen >= 3 {
                ctx.best_length = mlen;
                ctx.matches.push(Match {
                    off: offset_to_offbase(ctx.curr - match_index3),
                    len: u32::try_from(mlen).map_err(|_| Error::InvalidBlock)?,
                });
                ctx.mnum = 1;
                if mlen > ctx.sufficient_len || ctx.ip_idx + mlen == ctx.i_limit {
                    // skip insertion
                    self.next_to_update = ctx.curr + 1;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// BT-chain walk: iterates the candidate tree updating matches.
    /// Returns the remaining `nbCompares` (0 when a match exceeds
    /// `ZSTD_OPT_NUM`, so the dict search is skipped as in C).
    fn bt_chain_walk(&mut self, ctx: &mut MatchSearchCtx<'_>) -> Result<usize, Error> {
        let mut nb_compares = ctx.nb_compares;
        while nb_compares > 0 && ctx.match_index >= ctx.match_low {
            nb_compares -= 1;
            let next_ptr = 2 * (ctx.match_index & ctx.bt_mask);
            let mut match_length = ctx.common_smaller.min(ctx.common_larger);
            let match_idx = ctx.match_index - WINDOW_START_INDEX - self.base_shift;
            match_length += count_match(
                ctx.data,
                ctx.ip_idx + match_length,
                match_idx as usize + match_length,
                ctx.i_limit,
            );

            if match_length > ctx.best_length {
                if match_length
                    > (ctx.match_end_idx as usize).saturating_sub(ctx.match_index as usize)
                {
                    ctx.match_end_idx = ctx.match_index
                        + u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?;
                }
                ctx.best_length = match_length;
                ctx.matches.push(Match {
                    off: offset_to_offbase(ctx.curr - ctx.match_index),
                    len: u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?,
                });
                ctx.mnum += 1;
                if match_length > ZSTD_OPT_NUM {
                    return Ok(0);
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
        Ok(nb_compares)
    }

    /// Mirrors C `ZSTD_insertBtAndGetAllMatches` (noDict, mls != 3). `ip_idx`
    /// is the data index being searched; `i_limit` is the data-relative buffer
    /// end. Returns the found matches (off = offBase, len in bytes); may early
    /// return without updating `next_to_update`.
    fn insert_bt_and_get_all_matches(&mut self, ctx: &mut MatchSearchCtx<'_>) -> Result<(), Error> {
        ctx.bt_mask = self.bt_mask();
        ctx.curr =
            u32::try_from(ctx.ip_idx + WINDOW_START_INDEX as usize + self.base_shift as usize)
                .map_err(|_| Error::InvalidBlock)?;
        ctx.min_match = if ctx.mls == MinMatch3 { 3 } else { 4 };
        ctx.sufficient_len = (self.target_length as usize).min(ZSTD_OPT_NUM - 1);
        let h = hash_ptr(&ctx.data[ctx.ip_idx..], self.hash_log, ctx.mls) as usize;
        ctx.match_index = self.hash_table[h];
        ctx.bt_low = ctx.curr.saturating_sub(ctx.bt_mask);
        ctx.window_low = get_lowest_match_index(ctx.curr, self.window_low_limit, self.window_log);
        ctx.match_low = ctx.window_low.max(1);
        ctx.smaller_ptr = 2 * (ctx.curr & ctx.bt_mask);
        ctx.larger_ptr = ctx.smaller_ptr + 1;
        ctx.match_end_idx = ctx.curr + 8 + 1;
        ctx.mnum = 0;
        ctx.nb_compares = 1usize << self.search_log;
        ctx.common_smaller = 0;
        ctx.common_larger = 0;
        ctx.best_length = ctx.length_to_beat.saturating_sub(1) as usize;
        ctx.matches.clear();
        ctx.smaller_dummy = false;
        ctx.larger_dummy = false;

        if self.repcode_check(ctx)? {
            return Ok(());
        }

        if self.hc3_match(ctx)? {
            return Ok(());
        }

        // hashTable[h] = curr (Update Hash Table)
        self.hash_table[h] = ctx.curr;

        let remaining = self.bt_chain_walk(ctx)?;

        self.zero_chain_tail(
            ctx.smaller_ptr,
            ctx.larger_ptr,
            ctx.smaller_dummy,
            ctx.larger_dummy,
        );

        if ctx.dict_active && remaining > 0 {
            self.dict_chain_walk(ctx, remaining)?;
        }

        self.next_to_update = ctx.match_end_idx.saturating_sub(8).max(WINDOW_START_INDEX);
        Ok(())
    }

    /// Second search over the `CDict` finder tables (C `dictMatchState`
    /// block in `ZSTD_insertBtAndGetAllMatches`). Appends dict matches
    /// after the main walk when `nbCompares` remains.
    fn dict_chain_walk(
        &self,
        ctx: &mut MatchSearchCtx<'_>,
        mut nb_compares: usize,
    ) -> Result<(), Error> {
        let Some(dict) = self.dict_finder.as_ref() else {
            return Ok(());
        };
        let dms_high_limit = ctx.prefix_len + WINDOW_START_INDEX + self.base_shift;
        let dms_low_limit = WINDOW_START_INDEX;
        let dms_index_delta = ctx.window_low.saturating_sub(dms_high_limit);
        let dms_bt_mask = (1u32 << (dict.chain_log - 1)) - 1;
        let dms_bt_low = if dms_bt_mask < dms_high_limit - dms_low_limit {
            dms_high_limit - dms_bt_mask
        } else {
            dms_low_limit
        };
        let h = hash_ptr(&ctx.data[ctx.ip_idx..], dict.hash_log, ctx.mls) as usize;
        let mut dict_match_index = dict.hash_table[h];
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
                match_idx as usize + match_length,
                ctx.i_limit,
            );
            if match_length > ctx.best_length {
                if match_length
                    > (ctx.match_end_idx as usize)
                        .saturating_sub((dict_match_index + dms_index_delta) as usize)
                {
                    ctx.match_end_idx = dict_match_index
                        + dms_index_delta
                        + u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?;
                }
                ctx.best_length = match_length;
                ctx.matches.push(Match {
                    off: offset_to_offbase(ctx.curr - (dict_match_index + dms_index_delta)),
                    len: u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?,
                });
                ctx.mnum += 1;
                if match_length > ZSTD_OPT_NUM || ctx.ip_idx + match_length == ctx.i_limit {
                    break;
                }
            }
            if dict_match_index <= dms_bt_low {
                break;
            }
            if ctx
                .data
                .get(match_idx as usize + match_length)
                .copied()
                .unwrap_or(0)
                < ctx
                    .data
                    .get(ctx.ip_idx + match_length)
                    .copied()
                    .unwrap_or(0)
            {
                ctx.common_smaller = match_length;
                dict_match_index = dict.chain_table[(next_ptr + 1) as usize];
            } else {
                ctx.common_larger = match_length;
                dict_match_index = dict.chain_table[next_ptr as usize];
            }
        }
        Ok(())
    }

    /// Mirrors C `ZSTD_btGetAllMatches_internal` (noDict). `i_limit` is the
    /// data-relative buffer end (`iend` in C); `data` is the window slice
    /// (frame-relative positions).
    pub(crate) fn get_all_matches(&mut self, ctx: &mut MatchSearchCtx<'_>) -> Result<(), Error> {
        ctx.curr =
            u32::try_from(ctx.ip_idx + WINDOW_START_INDEX as usize + self.base_shift as usize)
                .map_err(|_| Error::InvalidBlock)?;
        ctx.dict_active = self.dict_finder.is_some()
            && ctx.i_limit <= ctx.prefix_len as usize + (1usize << self.window_log);
        ctx.dict_limit = if ctx.dict_active {
            ctx.prefix_len + WINDOW_START_INDEX + self.base_shift
        } else {
            WINDOW_START_INDEX + self.base_shift
        };
        if ctx.curr < self.next_to_update {
            ctx.matches.clear(); // skipped area
            return Ok(());
        }
        self.update_tree(
            ctx.data,
            u32::try_from(ctx.ip_idx).map_err(|_| Error::InvalidBlock)?,
            ctx.i_limit,
            ctx.mls,
        )?;
        self.insert_bt_and_get_all_matches(ctx)
    }
}

#[cfg(test)]
mod tests;
