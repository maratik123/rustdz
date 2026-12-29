//! Post-block splitter (C reference `ZSTD_compressBlock_splitBlock`).
//!
//! When the strategy allows splitting (`strategy >= ZSTD_btopt && windowLog >= 17`)
//! the block is partitioned into sub-blocks that each encode independently.
//! The estimate is a heuristic mirroring the C constants: the literals section
//! is estimated from a fresh Huffman table, and the sequences section with the
//! basic cross-entropy cost model. It is used only to compare block sizes, never
//! to decide final output — output comes from the real encoding path.

pub(crate) mod encode;
pub(crate) mod estimate;

pub(crate) use encode::{SplitBlockInput, encode_split_block};
pub(crate) use estimate::splitter_enabled;

#[cfg(test)]
mod tests;
