//! Shared helpers for the greedy/lazy chain strategies.

use crate::compress::hash_table::hash_ptr;
use crate::compress::params::{CParams, MinMatch};
#[cfg(test)]
use crate::compress::sequences::CompressSeq;
#[cfg(test)]
use crate::error::Error;

pub(crate) const HASH_READ_SIZE: usize = 8;

/// Prefix seeding, once per job: mirrors C `ZSTD_loadDictionaryContent`'s
/// greedy chain path. Positions [0, `prefix_len` - `HASH_READ_SIZE`) are inserted
/// into the tables (idx += 1, no lazy-skipping break), then nextToUpdate is
/// set to `prefix_len` (C: nextToUpdate = iend - base).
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
}

use crate::compress::strategy::greedy_row::{
    HASH_READ_SIZE as ROW_HASH_READ_SIZE, ROW_HASH_CACHE_SIZE, ROW_HASH_TAG_BITS,
    row_update_internal_impl,
};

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

/// Prefix seeding for the row path, mirroring C `loadDictionaryContent`'s
/// `ZSTD_row_update` path (memset tagTable + insert [0, `prefix_len` - `HASH_READ_SIZE`)),
/// useCache=0. The tag table is fresh per call, so the memset is implicit.
pub(crate) fn seed_row_prefix(
    hash_table: &mut Vec<u32>,
    tag_table: &mut [u8],
    data: &[u8],
    mls: MinMatch,
    layout: &RowLayout,
    prefix_len: usize,
    next_to_update: &mut usize,
) {
    let was_empty = hash_table.is_empty();
    if was_empty {
        hash_table.resize(1usize << layout.hash_log, 0);
    }
    if was_empty && prefix_len > 0 {
        let fi_end = prefix_len.saturating_sub(ROW_HASH_READ_SIZE);
        let mut hash_cache = [0u32; ROW_HASH_CACHE_SIZE];
        row_update_internal_impl(
            hash_table,
            tag_table,
            &mut hash_cache,
            data,
            mls,
            layout.hash_log_plus,
            layout.log,
            layout.mask,
            0,
            fi_end,
            false,
            0u64,
        );
        *next_to_update = prefix_len;
    }
}

#[cfg(test)]
pub(crate) type RowFnPtr = fn(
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

#[cfg(test)]
pub(crate) fn assert_row_signature(f: RowFnPtr) -> RowFnPtr {
    f
}

#[cfg(test)]
pub(crate) fn assert_row_dispatch_unresolved(f: RowFnPtr, strategy: crate::parameters::Strategy) {
    use crate::compress::params::MinMatch::MinMatch5;
    let _ = assert_row_signature(f);
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, strategy);
    let _ = params;
}
