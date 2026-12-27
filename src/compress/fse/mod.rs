//! FSE/tANS table building and bitstream encoding (Phase 3, subtask 3.1.3b).

pub(crate) mod encode;
pub(crate) mod table;

#[cfg(test)]
mod tests;

pub(crate) use encode::{
    BitCStream, CState, bit_cost, compress_using_c_table, encode_symbol, flush_c_state,
    init_c_state, init_c_state2,
};
pub(crate) use table::{
    CTable, build_c_table, normalize_count, optimal_table_log, rle_c_table, write_ncount_body,
};
