use super::SegmentCtx;
use crate::compress::block::{
    ColumnSegmentDispatch, DictMode, RowSegmentDispatch, dispatch_column_segment,
    dispatch_row_segment,
};
use crate::compress::strategy::double_fast::double_fast_sequences;
use crate::compress::strategy::fast::fast_sequences;
use crate::error::Error;
use crate::parameters::Strategy;

/// Runs the strategy for one segment. Returns `(bytes_appended,
/// internal_literal_sum)`: the total literal bytes the segment call added to
/// `shared.matcher.literals_buf` and the sum of the internal sequences'
/// `literals_length` (the difference is the trailing literal run).
///
/// Fast/DFast/greedy/lazy/lazy2/btlazy2 strategies write directly into
/// `shared.matcher.literals_buf` / `shared.matcher.seqs`. `DFast` clears the
/// output buffers at the start of the call, so it is handed per-segment temp
/// buffers and the results are appended by the wrapper afterwards.
fn fast_arm(ctx: &mut SegmentCtx<'_>) -> Result<(), Error> {
    let SegmentCtx {
        frame,
        seg_start,
        seg_end,
        prefix_len,
        params,
        shared,
        rep,
        ..
    } = ctx;
    let frame = *frame;
    let seg_start = *seg_start;
    let seg_end = *seg_end;
    let prefix_len = *prefix_len;
    let params = *params;
    shared.fast.rep_offset = [rep[0], rep[1]];
    fast_sequences(
        crate::compress::strategy::fast::FastSegmentInput {
            frame,
            block_start: seg_start,
            block_end: seg_end,
            prefix_len,
            params,
            table: &mut shared.matcher.hash_fast,
            state: &mut shared.fast,
            dict_prefix: shared.dict_flags.dict_prefix,
            input_wrap: shared.in_buff_wrap,
        },
        &mut shared.matcher.literals_buf,
        &mut shared.matcher.seqs,
    )?;
    rep[0] = shared.fast.rep_offset[0];
    rep[1] = shared.fast.rep_offset[1];
    Ok(())
}

fn dfast_arm(ctx: &mut SegmentCtx<'_>) -> Result<(usize, usize), Error> {
    let SegmentCtx {
        frame,
        seg_start,
        seg_end,
        prefix_len,
        params,
        shared,
        workspace,
        max_block_size,
        rep,
        first_block,
        ..
    } = ctx;
    let frame = *frame;
    let params = *params;
    let seg_start = *seg_start;
    let seg_end = *seg_end;
    let prefix_len = *prefix_len;
    let max_block_size = *max_block_size;
    shared.dfast.offset = [rep[0], rep[1], rep[2]];
    let mut temp_literals = Vec::new();
    let mut temp_seqs = Vec::new();
    double_fast_sequences(
        crate::compress::strategy::double_fast::DoubleFastSegmentInput {
            data: frame,
            block_start: seg_start,
            block_end: seg_end,
            prefix_len,
            params,
            long_table: &mut shared.matcher.hash_long,
            small_table: &mut shared.matcher.hash_small,
            shared: &mut shared.dfast,
            max_block_size,
            entropy: &mut workspace.entropy,
            seq_scratch: &mut workspace.sequences,
            probe_body: &mut workspace.block.probe_body,
            prev_huf: shared.prev_huf.as_ref(),
            prev_fse: &shared.fse,
            flags: crate::compress::strategy::double_fast::DoubleFastSegmentFlags {
                first_block: *first_block,
                dict_prefix: shared.dict_flags.dict_prefix,
                attach: false,
            },
            dict_params: None,
            dict_long_table: &mut shared.matcher.dict_long,
            dict_small_table: &mut shared.matcher.dict_small,
            input_wrap: shared.in_buff_wrap,
        },
        &mut temp_literals,
        &mut temp_seqs,
    )?;
    let internal_literal_sum: usize = temp_seqs.iter().map(|s| s.literals_length as usize).sum();
    shared
        .matcher
        .literals_buf
        .extend_from_slice(&temp_literals);
    rep[0] = shared.dfast.offset[0];
    rep[1] = shared.dfast.offset[1];
    shared.matcher.seqs.extend(temp_seqs);
    Ok((temp_literals.len(), internal_literal_sum))
}

fn row_arm(ctx: &mut SegmentCtx<'_>) -> Result<(), Error> {
    dispatch_row_segment(RowSegmentDispatch {
        strategy: ctx.strategy,
        frame: ctx.frame,
        start: ctx.seg_start,
        end: ctx.seg_end,
        prefix_len: ctx.prefix_len,
        params: ctx.params,
        rep: ctx.rep,
        next_to_update: ctx.next_to_update,
        hash_table: &mut ctx.shared.matcher.hash_table,
        tag_table: &mut ctx.shared.matcher.tag_table,
        hash_cache: &mut ctx.shared.matcher.hash_cache,
        hash_salt: ctx.hash_salt,
        hash_salt_entropy: ctx.hash_salt_entropy,
        dict_params: ctx.shared.dict_params.as_ref(),
        dict_hash_table: &mut ctx.shared.matcher.row_dict_hash,
        dict_tag_table: &mut ctx.shared.matcher.row_dict_tag,
        literals: &mut ctx.shared.matcher.literals_buf,
        seqs: &mut ctx.shared.matcher.seqs,
    })
}

fn column_arm(ctx: &mut SegmentCtx<'_>) -> Result<(), Error> {
    dispatch_column_segment(ColumnSegmentDispatch {
        strategy: ctx.strategy,
        frame: ctx.frame,
        start: ctx.seg_start,
        end: ctx.seg_end,
        prefix_len: ctx.prefix_len,
        params: ctx.params,
        rep: ctx.rep,
        next_to_update: ctx.next_to_update,
        hash_table: &mut ctx.shared.matcher.hash_table,
        chain_table: &mut ctx.shared.matcher.chain_table,
        dict_params: ctx.shared.dict_params.as_ref(),
        dict_hash_table: &mut ctx.shared.matcher.dict_hash,
        dict_chain_table: &mut ctx.shared.matcher.dict_chain,
        dict_copy: ctx.shared.dict_mode == DictMode::Copy,
        literals: &mut ctx.shared.matcher.literals_buf,
        seqs: &mut ctx.shared.matcher.seqs,
    })
}

/// Runs the strategy for one segment. Returns `(bytes_appended,
/// internal_literal_sum)`: the total literal bytes the segment call added to
/// `shared.matcher.literals_buf` and the sum of the internal sequences'
/// `literals_length` (the difference is the trailing literal run).
///
/// Fast/DFast/greedy/lazy/lazy2/btlazy2 strategies write directly into
/// `shared.matcher.literals_buf` / `shared.matcher.seqs`. `DFast` clears the
/// output buffers at the start of the call, so it is handed per-segment temp
/// buffers and the results are appended by the wrapper afterwards.
pub(crate) fn call_block_compressor(ctx: &mut SegmentCtx<'_>) -> Result<(usize, usize), Error> {
    let strategy = ctx.strategy;
    let seg_start = ctx.seg_start;
    let seg_end = ctx.seg_end;
    let row_enabled = ctx.row_enabled;
    if seg_start >= seg_end {
        return Ok((0, 0));
    }
    let literals_before = ctx.shared.matcher.literals_buf.len();
    let seqs_before = ctx.shared.matcher.seqs.len();
    match strategy {
        Strategy::Fast => fast_arm(ctx)?,
        Strategy::DFast => return dfast_arm(ctx),
        Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2 | Strategy::BtLazy2 => {
            if row_enabled
                && matches!(
                    strategy,
                    Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2
                )
            {
                // Row-based matchfinder (6.8.8.7d/8d): absolute positions,
                // persisted hash_table, wrapper-owned rep/next_to_update.
                row_arm(ctx)?;
            } else {
                column_arm(ctx)?;
            }
        }
        _ => return Err(Error::InvalidBlock),
    }
    let appended = ctx.shared.matcher.literals_buf.len() - literals_before;
    let internal_literal_sum: usize = ctx
        .shared
        .matcher
        .seqs
        .iter()
        .skip(seqs_before)
        .map(|s| s.literals_length as usize)
        .sum();
    Ok((appended, internal_literal_sum))
}
