pub(crate) mod btlazy2;
mod btopt_finder;
pub(crate) mod btopt_price;
pub(crate) mod btopt_sequences;
mod common;
pub(crate) mod double_fast;
pub(crate) mod fast;
pub(crate) mod greedy;
pub(crate) mod greedy_row;
pub(crate) mod lazy;
pub(crate) mod lazy2;
pub(crate) mod lazy_row;

use crate::common::RepStartType;
use crate::compress::params::CParams;
use crate::compress::strategy::greedy_row::ROW_HASH_CACHE_SIZE;

/// Per-segment absolute positioning + wrapper-owned `rep/next_to_update` state
/// for column-table matchfinders (greedy/lazy/lazy2/btlazy2). Destructured by
/// the caller so locals are unborrowed.
pub(crate) struct ColumnSegmentInput<'a> {
    pub frame: &'a [u8],
    pub start: usize,
    pub end: usize,
    pub prefix_len: usize,
    pub rep: &'a mut RepStartType,
    pub next_to_update: &'a mut usize,
    pub params: &'a CParams,
    pub hash_table: &'a mut Vec<u32>,
    pub chain_table: &'a mut Vec<u32>,
}

/// Per-segment absolute positioning + wrapper-owned `rep/next_to_update` state
/// for row-based matchfinders (`greedy_row/lazy_row`). The tag table and hash
/// cache are owned by the caller and persist per job (tag table zeroed
/// per call, resized only when empty). `hash_salt`/`hash_salt_entropy` are
/// the caller's job-level match state: the salt stays constant within a job
/// (C advances it only on a `CCtx` reset) and the entropy accumulates across
/// segments, mirroring C `matchState`.
/// Destructured by the caller so locals are unborrowed.
pub(crate) struct RowSegmentInput<'a> {
    pub frame: &'a [u8],
    pub start: usize,
    pub end: usize,
    pub prefix_len: usize,
    pub rep: &'a mut RepStartType,
    pub next_to_update: &'a mut usize,
    pub params: &'a CParams,
    pub hash_table: &'a mut Vec<u32>,
    pub tag_table: &'a mut Vec<u8>,
    pub hash_cache: &'a mut [u32; ROW_HASH_CACHE_SIZE],
    pub hash_salt: &'a mut u64,
    pub hash_salt_entropy: &'a mut u32,
}
