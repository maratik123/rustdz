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
pub(crate) mod row;

use crate::common::RepStartType;
use crate::compress::params::CParams;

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
    /// `CDict` parameters for the separate `dictMatchState` tables
    /// (attachDict only); `None` for the plain/copy paths.
    pub dict_params: Option<&'a CParams>,
    pub dict_hash_table: &'a mut Vec<u32>,
    pub dict_chain_table: &'a mut Vec<u32>,
    /// `CDict` copied into the `CCtx` (`ZSTD_resetCCtx_byCopyingCDict`):
    /// the column matchfinder then uses `extDict` semantics.
    pub dict_copy: bool,
}
