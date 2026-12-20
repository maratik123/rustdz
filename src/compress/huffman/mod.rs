//! Huffman table building and literals encoding (Phase 3).
//!
//! Faithful port of the C reference `HUF_sort` / `HUF_buildTree` /
//! `HUF_setMaxHeight` / `HUF_buildCTableFromTree`
//! (`zstd-rs/zstd-safe/zstd-sys/zstd/lib/compress/huf_compress.c`).

mod encode;
mod tree;

pub(crate) use encode::{
    encode_stream, encode_stream_4, estimate_compressed_size, optimal_huff_log, validate_c_table,
    write_header,
};
pub(crate) use tree::{HuffmanTable, build_table};

#[cfg(test)]
pub(crate) use encode::{cardinality, min_table_log};
#[cfg(test)]
pub(crate) use tree::{
    HUF_TABLELOG_MAX, NO_SYMBOL, Node, TABLE_NODES, node_at, node_at_mut, repay_cost,
};

#[cfg(test)]
mod tests;
