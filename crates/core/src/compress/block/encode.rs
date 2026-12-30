//! Block encoding: `encode_block` / `finish_compressed` and the compressed
//! body emission (entropy-confirm paths).

use super::dispatch::{BlockPipelineCtx, build_sequences};
use super::header::{
    MIN_PRESKIP_SIZE, RLE_MAX_LENGTH, block_header_bytes, encode_raw_block, encode_rle_block,
    min_gain,
};
use super::literals::{EncodeBodyCtx, encode_compressed_body};
use super::{EncodedLiteralSection, FrameShared, confirm_entropy_state};
use crate::common::RepHistory;
use crate::compress::ldm::RawSeqStore;
use crate::compress::params::CParams;
use crate::compress::sequences::{RepeatMode, demote_offcode_repeat_mode};
use crate::error::Error;
use crate::workspace::CompressWorkspace;

fn restore_state(
    shared: &mut FrameShared,
    saved_row_rep: RepHistory,
    saved_row_next_to_update: usize,
    saved_column_rep: RepHistory,
    saved_column_next_to_update: usize,
) {
    shared.row_rep = saved_row_rep;
    shared.row_next_to_update = saved_row_next_to_update;
    shared.column_rep = saved_column_rep;
    shared.column_next_to_update = saved_column_next_to_update;
    demote_offcode_repeat_mode(&mut shared.fse);
}

fn raw_fallback(
    shared: &mut FrameShared,
    saved_row_rep: RepHistory,
    saved_row_next_to_update: usize,
    saved_column_rep: RepHistory,
    saved_column_next_to_update: usize,
    data: &[u8],
    last_block: bool,
) -> Vec<u8> {
    restore_state(
        shared,
        saved_row_rep,
        saved_row_next_to_update,
        saved_column_rep,
        saved_column_next_to_update,
    );
    encode_raw_block(data, last_block)
}

/// Inputs for one block's encoding pass: frame window, block range and the
/// per-call scratch/state shared with the plain path.
pub(crate) struct EncodeBlockCtx<'a> {
    pub(crate) frame: &'a [u8],
    pub(crate) range: std::ops::Range<usize>,
    pub(crate) last_block: bool,
    pub(crate) first_block: bool,
    pub(crate) params: CParams,
    pub(crate) shared: &'a mut FrameShared,
    pub(crate) workspace: &'a mut CompressWorkspace,
    pub(crate) max_block_size: usize,
    pub(crate) external_seqs: Option<&'a mut RawSeqStore>,
}

/// Encodes one block: raw/RLE/compressed selection. `first_block` mirrors the
/// C reference, which suppresses RLE emission for the first frame block.
fn early_raw_block(shared: &mut FrameShared, data: &[u8], last_block: bool) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() < MIN_PRESKIP_SIZE {
        demote_offcode_repeat_mode(&mut shared.fse);
        return Some(encode_raw_block(data, last_block));
    }
    None
}

fn split_path(
    input: &crate::compress::split::SplitBlockInput,
    shared: &mut FrameShared,
    workspace: &mut CompressWorkspace,
    max_block_size: usize,
) -> Result<Vec<u8>, Error> {
    crate::compress::split::encode_split_block(
        input,
        shared,
        &mut workspace.block,
        max_block_size,
        &mut workspace.entropy,
        &mut workspace.sequences,
    )
}

pub(crate) fn encode_block(ctx: EncodeBlockCtx<'_>) -> Result<Vec<u8>, Error> {
    let EncodeBlockCtx {
        frame,
        range,
        last_block,
        first_block,
        params,
        shared,
        workspace,
        max_block_size,
        external_seqs,
    } = ctx;
    let data = &frame[range.clone()];
    // C-faithful pre-skip: below the minimum block size, never attempt compression.
    if let Some(raw) = early_raw_block(shared, data, last_block) {
        return Ok(raw);
    }
    workspace.block.block_body.clear();
    let saved_row_rep = shared.row_rep;
    let saved_next_to_update = shared.row_next_to_update;
    let saved_column_rep = shared.column_rep;
    let saved_column_next_to_update = shared.column_next_to_update;
    build_sequences(BlockPipelineCtx {
        frame,
        block_start: range.start,
        block_end: range.end,
        params,
        shared,
        workspace,
        max_block_size,
        external_seqs,
    })?;

    if crate::compress::split::splitter_enabled(&params) && shared.matcher.seqs.len() > 4 {
        // C seeds the split loop's dRep/cRep from prevCBlock->rep (the pre-match
        // persistent rep), not from the post-matcher write-back. Restore it here.
        shared.row_rep = saved_row_rep;
        let input = crate::compress::split::SplitBlockInput {
            data,
            last_block,
            first_block,
            params,
        };
        let result = split_path(&input, shared, workspace, max_block_size);
        if result.is_err() {
            restore_state(
                shared,
                saved_row_rep,
                saved_next_to_update,
                saved_column_rep,
                saved_column_next_to_update,
            );
        }
        return result;
    }
    let ctx = EncodeBodyCtx {
        params,
        prev_huf: shared.prev_huf.as_ref(),
        prev_fse: &shared.fse,
        max_block_size,
        entropy: &mut workspace.entropy,
        sequences: &mut workspace.sequences,
    };
    let section = encode_compressed_body(
        data,
        &shared.matcher.literals_buf,
        &shared.matcher.seqs,
        &mut workspace.block.block_body,
        ctx,
    )?;
    finish_compressed(FinishCtx {
        shared,
        workspace,
        params,
        data,
        section,
        first_block,
        last_block,
        saved_row_rep,
        saved_next_to_update,
        saved_column_rep,
        saved_column_next_to_update,
    })
}

/// Everything `finish_compressed` needs beyond the encoded body section.
struct FinishCtx<'a> {
    shared: &'a mut FrameShared,
    workspace: &'a CompressWorkspace,
    params: CParams,
    data: &'a [u8],
    section: EncodedLiteralSection,
    first_block: bool,
    last_block: bool,
    saved_row_rep: RepHistory,
    saved_next_to_update: usize,
    saved_column_rep: RepHistory,
    saved_column_next_to_update: usize,
}

/// RLE suppression + raw fallback + final compressed emission after the body
/// is encoded. `shared` is updated only on the compressed path.
fn finish_compressed(ctx: FinishCtx<'_>) -> Result<Vec<u8>, Error> {
    let FinishCtx {
        shared,
        workspace,
        params,
        data,
        section,
        first_block,
        last_block,
        saved_row_rep,
        saved_next_to_update,
        saved_column_rep,
        saved_column_next_to_update,
    } = ctx;
    let c_size = section.size;
    let all_identical = data.iter().all(|&b| b == data[0]);
    // RLE suppression (C reference: `cSize < rleMaxLength && ZSTD_isRLE(ip, srcSize)`
    // and not the first block).
    if !first_block && c_size < RLE_MAX_LENGTH && all_identical {
        restore_state(
            shared,
            saved_row_rep,
            saved_next_to_update,
            saved_column_rep,
            saved_column_next_to_update,
        );
        return Ok(encode_rle_block(
            data[0],
            u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?,
            last_block,
        ));
    }
    // Sequences-section decline (`last_count_size` guard): C returns 0,
    // so emit a raw block without confirming entropy tables (RLE above
    // takes precedence, as in C `cSeqsSize < rleMaxLength` check).
    if section.declined {
        return Ok(raw_fallback(
            shared,
            saved_row_rep,
            saved_next_to_update,
            saved_column_rep,
            saved_column_next_to_update,
            data,
            last_block,
        ));
    }
    // Savings accounting (C reference: `ZSTD_minGain`).
    let max_c_size = data.len() - min_gain(data.len(), params.strategy);
    if c_size >= max_c_size {
        return Ok(raw_fallback(
            shared,
            saved_row_rep,
            saved_next_to_update,
            saved_column_rep,
            saved_column_next_to_update,
            data,
            last_block,
        ));
    }
    if workspace.block.block_body.len() < data.len() {
        // C reference: the compressed block header stores the compressed
        // body size, not the regenerated size.
        // C `confirmRepcodesAndEntropyTables`: nextCBlock becomes prevCBlock.
        confirm_entropy_state(
            shared,
            section.fresh_table,
            RepeatMode::Check,
            section.next_fse,
        );
        let mut out = block_header_bytes(last_block, 2, u32::try_from(c_size).unwrap_or(0));
        out.extend_from_slice(&workspace.block.block_body);
        Ok(out)
    } else {
        Ok(raw_fallback(
            shared,
            saved_row_rep,
            saved_next_to_update,
            saved_column_rep,
            saved_column_next_to_update,
            data,
            last_block,
        ))
    }
}
