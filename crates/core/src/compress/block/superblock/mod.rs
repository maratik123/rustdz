//! Stage 6.8.7b3: super-block helper port wired into `encode_blocks` (`target_cblock_size` path).
//!
//! Mirrors `ZSTD_estimateSubBlockSize` / `sizeBlockSequences` /
//! `ZSTD_compressSubBlock_literal` / `ZSTD_compressSubBlock_sequences` /
//! `ZSTD_compressSubBlock` / `ZSTD_compressSubBlock_multi` (and the raw-block
//! fallback) from `zstd_compress_superblock.c`. Composed from small pieces;
//!

pub(crate) mod encode;
pub(crate) mod entropy;
pub(crate) mod estimate;
pub(crate) mod target_cblock;

pub(crate) use target_cblock::{TargetCblockCtx, TargetCblockFlags, target_cblock_encode_block};

#[cfg(test)]
pub(crate) use encode::derive_codes;
#[cfg(test)]
pub(crate) use encode::{
    SubBlockMultiInput, SubBlockSequencesInput, TARGET_CBLOCK_SIZE_MIN, compress_sub_block_multi,
    compress_sub_block_sequences,
};
#[cfg(test)]
pub(crate) use entropy::{
    EntropyBuildInput, EntropyCTables, EntropyMetadata, FseMetadata, HufMetadata,
    build_entropy_metadata, build_entropy_stats_literals, build_entropy_stats_sequences,
};
#[cfg(test)]
pub(crate) use estimate::{
    EntropyWriteFlags, SubBlockSizeInput, estimate_sub_block_size, size_block_sequences,
};
#[cfg(test)]
pub(crate) use target_cblock::TargetCblockOutput;

#[cfg(test)]
mod tests;
