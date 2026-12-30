//! Shared helpers for the greedy/lazy chain strategies.

use crate::common::{
    RepHistory, count_match, highbit32, offset_to_offbase, read_ne32, try_offbase_to_offset,
};
use crate::compress::hash_table::{ensure_table_size, hash_ptr};
use crate::compress::params::{CParams, MinMatch};
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::row::ROW_HASH_TAG_BITS;
use crate::error::Error;

pub(crate) use crate::compress::consts::HASH_READ_SIZE;

/// Prefix seeding, once per job: mirrors C `ZSTD_loadDictionaryContent`'s
/// greedy chain path. Positions [0, `prefix_len` - `HASH_READ_SIZE`) are inserted
/// into the tables (idx += 1, no lazy-skipping break), then nextToUpdate is
/// set to `prefix_len` (C: nextToUpdate = iend - base).
fn seed_prefix_loop(
    frame: &[u8],
    hash_log: u8,
    chain_log: u8,
    prefix_len: usize,
    mls: MinMatch,
    hash_table: &mut [u32],
    chain_table: &mut [u32],
) {
    let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
    let mask = (1usize << chain_log) - 1;
    let mut idx = 0usize;
    while idx < fi_end {
        let h = hash_ptr(&frame[idx..], hash_log, mls);
        chain_table[idx & mask] = hash_table[h as usize];
        // Stored as `idx + 1`: 0 is the empty sentinel (C indices
        // start at `ZSTD_WINDOW_START_INDEX` = 2).
        hash_table[h as usize] = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        idx += 1;
    }
}

pub(crate) fn seed_prefix_tables(
    frame: &[u8],
    params: &CParams,
    prefix_len: usize,
    mls: MinMatch,
    hash_table: &mut Vec<u32>,
    chain_table: &mut Vec<u32>,
    next_to_update: &mut usize,
) {
    if hash_table.is_empty() && prefix_len > 0 {
        ensure_table_size(chain_table, params.chain_log.get());
        ensure_table_size(hash_table, params.hash_log.get());
        seed_prefix_loop(
            frame,
            params.hash_log.get(),
            params.chain_log.get(),
            prefix_len,
            mls,
            &mut *hash_table,
            &mut *chain_table,
        );
        *next_to_update = prefix_len;
    }
}

/// Row-table layout shared by the greedy/lazy row matchfinders.
pub(crate) struct RowLayout {
    pub log: u8,
    pub mask: usize,
    pub hash_log_plus: u8,
    pub hash_log: u8,
}

pub(crate) fn row_layout(params: &CParams) -> RowLayout {
    let row_log = params.search_log.get().clamp(4, 6);
    let row_mask = (1usize << row_log) - 1;
    let row_hash_log = params.hash_log.get().saturating_sub(row_log);
    let row_hash_log_plus = row_hash_log + ROW_HASH_TAG_BITS;
    RowLayout {
        log: row_log,
        mask: row_mask,
        hash_log_plus: row_hash_log_plus,
        hash_log: params.hash_log.get(),
    }
}

/// Sentinel used when no search candidate improved the current match (mirrors the missing-candidate case in the C reference).
pub(crate) const OFFSET_BASE_CANDIDATE: u32 = 999_999_999;

/// Repcode check at `ip + 1` (depth != 0: does NOT store immediately).
pub(crate) fn repcode_first_match(data: &[u8], ip: usize, offset_1: u32, iend: usize) -> usize {
    if offset_1 == 0 || ip + 1 < offset_1 as usize {
        return 0;
    }
    if read_ne32(data, ip + 1 - offset_1 as usize) == read_ne32(data, ip + 1) {
        count_match(data, ip + 1 + 4, ip + 1 + 4 - offset_1 as usize, iend) + 4
    } else {
        0
    }
}

/// Appends the literal run and pushes a plain sequence; returns the new `ip`
/// (`start + match_length`).
pub(crate) fn emit_sequence(
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
    data: &[u8],
    anchor: usize,
    start: usize,
    offbase: u32,
    match_length: usize,
) -> Result<usize, Error> {
    let lit_length = start - anchor;
    literals.extend_from_slice(&data[anchor..start]);
    sequences.push(CompressSeq {
        literals_length: u32::try_from(lit_length).map_err(|_| Error::InvalidBlock)?,
        off_base: offbase,
        match_length: u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?,
    });
    Ok(start + match_length)
}

/// Immediate repcode drain (noDict): pushes repcode sequences while the rep
/// pattern is still present. Takes `ip` by reference (mutated through the
/// loop) and returns the final `ip`. The caller sets `anchor = ip`.
pub(crate) fn drain_repcodes(
    data: &[u8],
    ilimit: usize,
    iend: usize,
    ip: usize,
    offset: &mut [u32; 2],
    sequences: &mut Vec<CompressSeq>,
) -> Result<usize, Error> {
    let mut ip = ip;
    while ip <= ilimit
        && offset[1] > 0
        && read_ne32(data, ip) == read_ne32(data, ip.saturating_sub(offset[1] as usize))
    {
        let drain_length = count_match(data, ip + 4, ip + 4 - offset[1] as usize, iend) + 4;
        offset.swap(1, 0);
        sequences.push(CompressSeq {
            literals_length: 0,
            off_base: 1,
            match_length: u32::try_from(drain_length).map_err(|_| Error::InvalidBlock)?,
        });
        ip += drain_length;
    }
    Ok(ip)
}

/// Repcode search at `ip` inside the lazy loops (depth >= 1); returns the
/// matched length or 0.
pub(crate) fn repcode_match_at(data: &[u8], ip: usize, offset_1: u32, iend: usize) -> usize {
    if offset_1 == 0 {
        return 0;
    }
    if read_ne32(data, ip) == read_ne32(data, ip.saturating_sub(offset_1 as usize)) {
        count_match(data, ip + 4, ip + 4 - offset_1 as usize, iend) + 4
    } else {
        0
    }
}

/// `dictMatchState` repcode check at `ip + 1`: the rep match may lie in the
/// dictionary, where C rejects it when `repIndex + 4 > prefix_len`
/// (`ZSTD_index_overlap_check`). The frame is contiguous, so the plain
/// `count_match` from `ip + 4` is equivalent to C `count_2segments`.
pub(crate) fn dms_repcode_first_match(
    data: &[u8],
    ip: usize,
    offset_1: u32,
    iend: usize,
    prefix_len: usize,
) -> usize {
    if offset_1 == 0 || ip + 1 < offset_1 as usize {
        return 0;
    }
    let rep_pos = ip + 1 - offset_1 as usize;
    if rep_pos < prefix_len && rep_pos + 4 > prefix_len {
        return 0;
    }
    if read_ne32(data, rep_pos) == read_ne32(data, ip + 1) {
        count_match(data, ip + 1 + 4, rep_pos + 4, iend) + 4
    } else {
        0
    }
}

/// `dictMatchState` repcode search at `ip` (depth >= 1 lazy loops), with the
/// same dict-boundary guard as `dms_repcode_first_match`.
pub(crate) fn dms_repcode_match_at(
    data: &[u8],
    ip: usize,
    offset_1: u32,
    iend: usize,
    prefix_len: usize,
) -> usize {
    if offset_1 == 0 || ip < offset_1 as usize {
        return 0;
    }
    let rep_pos = ip - offset_1 as usize;
    if rep_pos < prefix_len && rep_pos + 4 > prefix_len {
        return 0;
    }
    if read_ne32(data, rep_pos) == read_ne32(data, ip) {
        count_match(data, ip + 4, rep_pos + 4, iend) + 4
    } else {
        0
    }
}

fn improve_repcode(
    ml_rep: usize,
    match_length: &mut usize,
    offbase: &mut u32,
    start: &mut usize,
    ip: usize,
) -> Result<(), Error> {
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

/// Inputs for the `dictMatchState` lazy repcode check at `ip` (depth-1
/// loop): the frame and rep offset, the dict `prefix_len` guard, and the
/// best-match state to improve.
pub(crate) struct DmsLazyRepcodeInput<'a> {
    pub data: &'a [u8],
    pub ip: usize,
    pub offset_1: u32,
    pub iend: usize,
    pub prefix_len: usize,
    pub match_length: &'a mut usize,
    pub offbase: &'a mut u32,
    pub start: &'a mut usize,
}

/// `dictMatchState` version of `lazy_repcode_at` (depth-1 loop).
pub(crate) fn dms_lazy_repcode_at(input: DmsLazyRepcodeInput<'_>) -> Result<(), Error> {
    let DmsLazyRepcodeInput {
        data,
        ip,
        offset_1,
        iend,
        prefix_len,
        match_length,
        offbase,
        start,
    } = input;
    improve_repcode(
        dms_repcode_match_at(data, ip, offset_1, iend, prefix_len),
        match_length,
        offbase,
        start,
        ip,
    )
}

/// `dictMatchState` immediate repcode drain: like `drain_repcodes`, but the
/// rep match may lie in the dictionary (guarded as above).
pub(crate) fn dms_drain_repcodes(
    data: &[u8],
    ilimit: usize,
    iend: usize,
    ip: usize,
    offset: &mut [u32; 2],
    prefix_len: usize,
    sequences: &mut Vec<CompressSeq>,
) -> Result<usize, Error> {
    let mut ip = ip;
    while ip <= ilimit && offset[1] > 0 {
        let Some(rep_pos) = ip.checked_sub(offset[1] as usize) else {
            break;
        };
        if rep_pos < prefix_len && rep_pos + 4 > prefix_len {
            break;
        }
        if read_ne32(data, rep_pos) != read_ne32(data, ip) {
            break;
        }
        let drain_length = count_match(data, ip + 4, rep_pos + 4, iend) + 4;
        offset.swap(1, 0);
        sequences.push(CompressSeq {
            literals_length: 0,
            off_base: 1,
            match_length: u32::try_from(drain_length).map_err(|_| Error::InvalidBlock)?,
        });
        ip += drain_length;
    }
    Ok(ip)
}

/// `dictMatchState` catch-up: back-track only while the match stays strictly
/// above its segment start (dict start `0` or input start `prefix_len`).
pub(crate) const fn backtrack_dms(
    data: &[u8],
    anchor: usize,
    start: &mut usize,
    offbase: u32,
    match_length: &mut usize,
    offsets: &mut [u32; 2],
    prefix_len: usize,
) {
    if let Some(offset) = try_offbase_to_offset(offbase) {
        while *start > anchor && *start > offset as usize {
            let match_pos = *start - offset as usize;
            if match_pos == prefix_len || data[*start - 1] != data[match_pos - 1] {
                break;
            }
            *start -= 1;
            *match_length += 1;
        }
        offsets[1] = offsets[0];
        offsets[0] = offset;
    }
}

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
    improve_repcode(
        repcode_match_at(data, ip, offset_1, iend),
        match_length,
        offbase,
        start,
        ip,
    )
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

/// Dictionary mode for the column matchfinder (C `ZSTD_dictMode_e`):
/// `NoDict` (prefix seeded into the main tables), `ExtDict` (`CDict` copied,
/// dict positions in the main tables below `prefix_len`), or
/// `DictMatchState` (attachDict, separate dict tables, main tables input-only).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ColumnDictMode {
    NoDict,
    ExtDict,
    DictMatchState,
}

/// Separate `dictMatchState` tables built once per job from the `CDict`
/// parameters (C `dms`): entries stored as `index + 1`, 0 = empty.
pub(crate) struct DictColumnCtx<'a> {
    pub hash_table: &'a mut Vec<u32>,
    pub chain_table: &'a mut Vec<u32>,
    pub hash_log: u8,
    pub chain_log: u8,
    pub prefix_len: usize,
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
    pub dict_mode: ColumnDictMode,
    pub prefix_len: usize,
    pub dict: Option<DictColumnCtx<'a>>,
}

fn current_ml_at(
    data: &[u8],
    ip: usize,
    match_index: usize,
    i_limit: usize,
    head_only: bool,
    tail_ml: usize,
) -> usize {
    if head_only {
        if read_ne32(data, match_index) == read_ne32(data, ip) {
            return count_match(data, ip + 4, match_index + 4, i_limit) + 4;
        }
        return 0;
    }
    if read_ne32(data, match_index + tail_ml - 3) == read_ne32(data, ip + tail_ml - 3) {
        return count_match(data, ip, match_index, i_limit);
    }
    0
}

fn improve_best_col(
    ml: &mut usize,
    offbase_found: &mut u32,
    curr: usize,
    match_index: usize,
    ip: usize,
    current_ml: usize,
    i_limit: usize,
) -> bool {
    if current_ml > *ml {
        *ml = current_ml;
        *offbase_found = offset_to_offbase(u32::try_from(curr - match_index).unwrap_or(u32::MAX));
        return ip + current_ml == i_limit;
    }
    false
}

/// Inputs for [`ColumnState::new`]: the per-segment
/// [`ColumnSegmentInput`](crate::compress::strategy::ColumnSegmentInput)
/// subset the state needs (frame, params, the main and `dictMatchState`
/// tables, insert cursor, minimum match, prefix length and dict mode).
pub(crate) struct ColumnStateInput<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) params: &'a CParams,
    pub(crate) hash_table: &'a mut Vec<u32>,
    pub(crate) chain_table: &'a mut Vec<u32>,
    pub(crate) next_to_update: usize,
    pub(crate) mls: MinMatch,
    pub(crate) dict_params: Option<&'a CParams>,
    pub(crate) dict_hash_table: &'a mut Vec<u32>,
    pub(crate) dict_chain_table: &'a mut Vec<u32>,
    pub(crate) prefix_len: usize,
    pub(crate) dict_mode: ColumnDictMode,
}

impl<'a> ColumnState<'a> {
    /// Builds a column state. Tables are NOT cleared per call (they persist
    /// per job for the LDM wrapper): they are resized only when empty, which
    /// is the plain path / first-call case. The caller clears the tables when
    /// a fresh per-segment state is wanted (see `build_sequences`).
    pub(crate) fn new(input: ColumnStateInput<'a>) -> Self {
        let ColumnStateInput {
            data,
            params,
            hash_table,
            chain_table,
            next_to_update,
            mls,
            dict_params,
            dict_hash_table,
            dict_chain_table,
            prefix_len,
            dict_mode,
        } = input;
        ensure_table_size(hash_table, params.hash_log.get());
        ensure_table_size(chain_table, params.chain_log.get());
        // `dictMatchState`: build the separate dict tables once per job
        // (C `ZSTD_loadDictionaryContent` for the `CDict`), main tables
        // stay input-only.
        let dict = match (dict_mode, dict_params) {
            (ColumnDictMode::DictMatchState, Some(dp)) if prefix_len > 0 => {
                let was_empty = ensure_table_size(dict_hash_table, dp.hash_log.get());
                ensure_table_size(dict_chain_table, dp.chain_log.get());
                if was_empty {
                    seed_prefix_loop(
                        data,
                        dp.hash_log.get(),
                        dp.chain_log.get(),
                        prefix_len,
                        mls,
                        &mut *dict_hash_table,
                        &mut *dict_chain_table,
                    );
                }
                Some(DictColumnCtx {
                    hash_table: &mut *dict_hash_table,
                    chain_table: &mut *dict_chain_table,
                    hash_log: dp.hash_log.get(),
                    chain_log: dp.chain_log.get(),
                    prefix_len,
                })
            }
            _ => None,
        };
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
            dict_mode,
            prefix_len,
            dict,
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
            self.hash_table[h as usize] = u32::try_from(idx + 1).unwrap_or(u32::MAX);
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
        // C `lowLimit`: extDict keeps the whole dict valid (0); DMS main
        // tables hold input only, so the bound is `prefix_len`; noDict
        // uses the window bound.
        let low_limit = match self.dict_mode {
            ColumnDictMode::DictMatchState => self.prefix_len,
            ColumnDictMode::ExtDict => 0,
            ColumnDictMode::NoDict => within_max_distance,
        };
        let min_chain = curr.saturating_sub(self.chain_size());
        let mut nb_attempts = 1usize << self.search_log;
        let mut ml = ml_init;
        let mut offbase_found = u32::MAX;

        // Entries are stored as `index + 1`; 0 is the empty sentinel.
        let mut match_raw = self.insert_and_find_first_index(curr, mls);

        // Hoist loop invariants: data/chain_table slices, masks and limits.
        let data = self.data;
        let chain_table = self.chain_table.as_slice();
        let chain_mask = self.chain_mask();

        while match_raw >= 1 && nb_attempts > 0 {
            let match_index = match_raw - 1;
            if match_index < low_limit {
                break;
            }
            let current_ml = current_ml_at(
                data,
                ip,
                match_index,
                i_limit,
                self.dict_mode == ColumnDictMode::ExtDict && match_index < self.prefix_len,
                ml,
            );
            if improve_best_col(
                &mut ml,
                &mut offbase_found,
                curr,
                match_index,
                ip,
                current_ml,
                i_limit,
            ) {
                break;
            }
            if match_index <= min_chain {
                break;
            }
            match_raw = chain_table[match_index & chain_mask] as usize;
            nb_attempts -= 1;
        }

        // `dictMatchState`: search the separate dict tables with the
        // `nb_attempts` left after the main search.
        if let Some(dict) = &self.dict {
            let dict_hash = dict.hash_table.as_slice();
            let dict_chain = dict.chain_table.as_slice();
            let dict_chain_mask = (1usize << dict.chain_log) - 1;
            let dict_chain_size = 1usize << dict.chain_log;
            let dict_min_chain = dict.prefix_len.saturating_sub(dict_chain_size);
            let mut dict_raw =
                dict_hash[hash_ptr(&data[ip..], dict.hash_log, mls) as usize] as usize;
            while dict_raw >= 1 && nb_attempts > 0 {
                let match_index = dict_raw - 1;
                let current_ml = current_ml_at(data, ip, match_index, i_limit, true, 0);
                if improve_best_col(
                    &mut ml,
                    &mut offbase_found,
                    curr,
                    match_index,
                    ip,
                    current_ml,
                    i_limit,
                ) {
                    break;
                }
                if match_index <= dict_min_chain {
                    break;
                }
                dict_raw = dict_chain[match_index & dict_chain_mask] as usize;
                nb_attempts -= 1;
            }
        }
        (ml, offbase_found)
    }
}

/// Write back the wrapper-owned state: save reps for next block and rotate the
/// saved offsets when `offset_1` became valid again.
pub(crate) const fn write_back(
    rep: &mut RepHistory,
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
    rep.arr[0] = if offset[0] != 0 {
        offset[0]
    } else {
        offset_saved1
    };
    rep.arr[1] = if offset[1] != 0 {
        offset[1]
    } else {
        offset_saved2
    };
}
