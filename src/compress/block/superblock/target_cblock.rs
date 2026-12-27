//! Target-cblock (`targetCBlockSize`) encoding for super-blocks.

use super::encode::{
    SubBlockMultiInput, compress_sub_block_multi, is_rle, maybe_rle, no_compress_block,
};
use super::entropy::{EntropyBuildInput, EntropyCTables, build_entropy_metadata};
use crate::common::RepStartType;
use crate::compress::block::{encode_rle_block, min_gain};
use crate::compress::huffman::HuffmanTable;
use crate::compress::sequences::{
    FseEntropy, RepeatMode, SeqStore, SymbolEncodingType, demote_offcode_repeat_mode,
};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::EntropyScratch;

// Post-block carry-forward state produced by the targetCBlockSize path.
// On accept, `confirmed` is true and the caller must carry the fresh
// tables (`huf`/`fse`); on fallback/RLE, `confirmed` is false and the
// carried state is the caller's previous one (offcode Valid->Check per the
// C caller).
pub(crate) struct TargetCblockOutput {
    #[cfg(test)]
    pub c_size: usize,
    pub confirmed: bool,
    /// Fresh (built) huf table; only meaningful for carrying a new `prev_huf`
    /// when `fresh_huf` is true.
    pub huf: HuffmanTable,
    pub fresh_huf: bool,
    /// Hmm: repeat mode from the fresh literals build; meaning carried only
    /// with `fresh_huf == true`.
    pub huf_repeat_mode: RepeatMode,
    pub fse: FseEntropy,
    pub next_rep: RepStartType,
}

/// Port of C `ZSTD_compressBlock_targetCBlockSize_body`. Appends the block
/// bytes to `dst` (never truncates; callers truncate on accept-failure
/// themselves) and reports what was written + which state to carry forward.
/// `bss_compress` mirrors `bss == ZSTDbss_compress`; when false the body goes
/// straight to the raw fallback.
///
/// The C caller (`ZSTD_compressBlock_targetCBlockSize`) demotes the carried
/// offcode repeatMode Valid -> Check after the body returns, so this port
/// performs the same demotion on the returned `fse` regardless of path.
/// Boolean flags carried by the targetCBlockSize body path.
#[derive(Clone, Copy)]
pub(crate) struct TargetCblockFlags {
    pub bss_compress: bool,
    pub is_first_block: bool,
    pub last_block: bool,
}

/// Inputs for `ZSTD_compressBlock_targetCBlockSize_body`.
pub(crate) struct TargetCblockCtx<'a> {
    pub src: &'a [u8],
    pub store: &'a SeqStore,
    pub literals: &'a [u8],
    pub flags: TargetCblockFlags,
    pub target_cblock_size: usize,
    pub prev_huf: &'a HuffmanTable,
    pub prev_huf_repeat_mode: RepeatMode,
    pub prev_fse: &'a FseEntropy,
    pub prev_rep: RepStartType,
    pub strategy: Strategy,
    pub literals_compression_disabled: bool,
    pub optimal_depth: bool,
    pub dst: &'a mut Vec<u8>,
    pub dst_cap: usize,
    pub entropy_scratch: &'a mut EntropyScratch,
}

/// Mutable scratch + destination + repcode plumbing shared by the sub-block
/// accept path.
struct BssAcceptInput<'a> {
    store: &'a SeqStore,
    src: &'a [u8],
    literals: &'a [u8],
    last_block: bool,
    target_cblock_size: usize,
    prev_huf: &'a HuffmanTable,
    prev_huf_repeat_mode: RepeatMode,
    prev_fse: &'a FseEntropy,
    prev_rep: RepStartType,
    strategy: Strategy,
    literals_compression_disabled: bool,
    optimal_depth: bool,
    dst: &'a mut Vec<u8>,
    dst_cap: usize,
    scratch: &'a mut EntropyScratch,
    next_rep: &'a mut RepStartType,
}

/// The `ZSTD_compressSubBlock_multi` accept path; returns Some only on a
/// confirmed super-block (caller early-returns). On rejection the dst slice
/// is truncated back to `ostart` and None is returned (raw fallback).
fn compress_bss_path(input: &mut BssAcceptInput<'_>) -> Result<Option<TargetCblockOutput>, Error> {
    let literals = input.literals;
    let store = input.store;
    let build = build_entropy_metadata(EntropyBuildInput {
        literals,
        store,
        prev_huf: input.prev_huf,
        prev_huf_repeat_mode: input.prev_huf_repeat_mode,
        prev_fse: input.prev_fse,
        strategy: input.strategy,
        literals_compression_disabled: input.literals_compression_disabled,
        optimal_depth: input.optimal_depth,
        scratch: input.scratch,
    })?;
    let write_lit_entropy = matches!(build.metadata.huf.h_type, SymbolEncodingType::Compressed);
    let tables = EntropyCTables {
        huf: build.huf.clone(),
        fse: build.fse.clone(),
    };
    let ostart = input.dst.len();
    let mut next_rep = input.prev_rep;
    let c_size = compress_sub_block_multi(SubBlockMultiInput {
        store,
        data: input.src,
        literals,
        seqs: store.sequences.as_slice(),
        entropy: &tables,
        meta: &build.metadata,
        prev_rep: input.prev_rep,
        last_block: input.last_block,
        target_cblock_size: input.target_cblock_size,
        write_lit_entropy_init: write_lit_entropy,
        write_seq_entropy_init: true,
        dst: input.dst,
        dst_cap: input.dst_cap,
        entropy_scratch: input.scratch,
        next_rep: &mut next_rep,
    })?;
    let src_size = input.src.len();
    let max_c_size = src_size.saturating_sub(min_gain(src_size, input.strategy));
    let block_header_size = 3usize; // C `ZSTD_blockHeaderSize`
    if c_size == 0 || c_size >= max_c_size + block_header_size {
        // else: superblock rejected -> raw fallback, no confirm.
        input.dst.truncate(ostart);
        return Ok(None);
    }
    let fresh_huf = matches!(build.metadata.huf.h_type, SymbolEncodingType::Compressed);
    let mut fse = build.fse.clone();
    // Mirrors C's caller: demote the fresh (now carried) offcode.
    demote_offcode_repeat_mode(&mut fse);
    *input.next_rep = next_rep;
    Ok(Some(TargetCblockOutput {
        #[cfg(test)]
        c_size: input.dst.len() - ostart,
        confirmed: true,
        huf: build.huf.clone(),
        fresh_huf,
        huf_repeat_mode: build.huf_repeat_mode,
        fse,
        next_rep,
    }))
}

/// Port of C `ZSTD_compressBlock_targetCBlockSize_body`. Appends the block
/// bytes to `dst` (never truncates; callers truncate on accept-failure
/// themselves) and reports what was written + which state to carry forward.
/// `flags.bss_compress` mirrors `bss == ZSTDbss_compress`; when false the body
/// goes straight to the raw fallback.
///
/// The C caller (`ZSTD_compressBlock_targetCBlockSize`) demotes the carried
/// offcode repeatMode Valid -> Check after the body returns, so this port
/// performs the same demotion on the returned `fse` regardless of path.
pub(crate) fn target_cblock_encode_block(
    ctx: TargetCblockCtx<'_>,
) -> Result<TargetCblockOutput, Error> {
    let TargetCblockCtx {
        src,
        store,
        literals,
        flags,
        target_cblock_size,
        prev_huf,
        prev_huf_repeat_mode,
        prev_fse,
        prev_rep,
        strategy,
        literals_compression_disabled,
        optimal_depth,
        dst,
        dst_cap,
        entropy_scratch,
    } = ctx;
    let dst = &mut *dst;

    // RLE first, mirrors the body (suppressed for the first frame block).
    if !flags.is_first_block && maybe_rle(store.sequences.as_slice(), literals.len()) && is_rle(src)
    {
        let count = u32::try_from(src.len()).map_err(|_| Error::InvalidBlock)?;
        let bytes = encode_rle_block(src[0], count, flags.last_block);
        dst.extend_from_slice(&bytes);
        let mut fse = prev_fse.clone();
        if fse.offcode_repeat_mode == RepeatMode::Valid {
            fse.offcode_repeat_mode = RepeatMode::Check;
        }
        return Ok(TargetCblockOutput {
            #[cfg(test)]
            c_size: bytes.len(),
            confirmed: false,
            huf: prev_huf.clone(),
            fresh_huf: false,
            huf_repeat_mode: prev_huf_repeat_mode,
            fse,
            next_rep: prev_rep,
        });
    }

    let out_huf = prev_huf.clone();
    let fresh_huf = false;
    let out_huf_repeat_mode = prev_huf_repeat_mode;
    let mut out_fse = prev_fse.clone();
    let out_rep = prev_rep;

    if flags.bss_compress {
        let mut next_rep = prev_rep;
        let mut input = BssAcceptInput {
            store,
            src,
            literals,
            last_block: flags.last_block,
            target_cblock_size,
            prev_huf,
            prev_huf_repeat_mode,
            prev_fse,
            prev_rep,
            strategy,
            literals_compression_disabled,
            optimal_depth,
            dst,
            dst_cap,
            scratch: entropy_scratch,
            next_rep: &mut next_rep,
        };
        if let Some(out) = compress_bss_path(&mut input)? {
            return Ok(out);
        }
    }
    #[cfg(test)]
    let before = dst.len();
    no_compress_block(dst, dst_cap, src, flags.last_block)?;
    if out_fse.offcode_repeat_mode == RepeatMode::Valid {
        out_fse.offcode_repeat_mode = RepeatMode::Check;
    }
    Ok(TargetCblockOutput {
        #[cfg(test)]
        c_size: dst.len() - before,
        confirmed: false,
        huf: out_huf,
        fresh_huf,
        huf_repeat_mode: out_huf_repeat_mode,
        fse: out_fse,
        next_rep: out_rep,
    })
}
