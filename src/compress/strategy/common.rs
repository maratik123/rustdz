//! Shared helpers for the greedy/lazy chain strategies.

use crate::compress::hash_table::hash_ptr;
use crate::compress::params::{CParams, MinMatch};
use crate::compress::strategy::greedy_row::ROW_HASH_TAG_BITS;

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
