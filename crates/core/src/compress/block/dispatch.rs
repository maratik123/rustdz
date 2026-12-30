//! Strategy dispatch for one block: btopt branch, fast/dfast arms, and the
//! shared row/column segment dispatch used by both the plain path and the
//! LDM wrapper (`crate::compress::ldm::block`).

use super::match_finding::longest_match;
use super::{DictMode, FrameShared};
use crate::common::RepStartType;
use crate::compress::hash_table::{HashTable, hash_ptr};
use crate::compress::ldm::RawSeqStore;
use crate::compress::params::CParams;
use crate::compress::params::resolve_row_match_finder;
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::btlazy2::btlazy2_sequences;
use crate::compress::strategy::btopt_sequences::{
    BtOptShared, btopt_sequences_frame, btultra2_sequences_frame,
};
use crate::compress::strategy::double_fast::double_fast_sequences;
use crate::compress::strategy::fast::fast_sequences;
use crate::compress::strategy::greedy::greedy_sequences;
use crate::compress::strategy::greedy_row::greedy_row_sequences;
use crate::compress::strategy::lazy::lazy_sequences;
use crate::compress::strategy::lazy_row::{lazy_row_sequences, lazy2_row_sequences};
use crate::compress::strategy::lazy2::lazy2_sequences;
use crate::compress::strategy::row::{ROW_HASH_CACHE_SIZE, RowSegmentInput};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::CompressWorkspace;

pub(crate) fn scan_block_sequences(
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    table: &mut HashTable,
    params: &CParams,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let window_size = 1usize << params.window_log.get();
    let mut pending_start = block_start;
    let mut pos = block_start;
    while pos < block_end {
        let hash = hash_ptr(&frame[pos..], params.hash_log.get(), params.min_match);
        let min_match = params.min_match as usize;
        let match_found = longest_match(
            frame,
            table,
            pos,
            window_size,
            min_match,
            params.hash_log.get(),
            params.min_match,
        );
        table.insert(hash, u32::try_from(pos).map_err(|_| Error::InvalidBlock)?);
        if let Some(m) = match_found {
            let length = (m.length as usize).min(block_end - pos);
            literals.extend_from_slice(&frame[pending_start..pos]);
            sequences.push(CompressSeq::plain(
                u32::try_from(pos - pending_start).map_err(|_| Error::InvalidBlock)?,
                m.offset,
                u32::try_from(length).map_err(|_| Error::InvalidBlock)?,
            )?);
            pos += length;
            pending_start = pos;
        } else {
            pos += 1;
        }
    }
    if pending_start < block_end {
        literals.extend_from_slice(&frame[pending_start..block_end]);
    }
    Ok(())
}

/// BtOpt/BtUltra/BtUltra2 dispatch (frame-persistent finder state).
/// Returns `true` when the block was handled (outputs live in `matcher`).
fn btopt_branch(
    params: &CParams,
    shared: &mut FrameShared,
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    external_seqs: Option<&mut RawSeqStore>,
) -> Result<bool, Error> {
    let prefix_len = shared.prefix_len;
    let dict_prefix = shared.dict_flags.dict_prefix;
    let strategy = params.strategy;
    if prefix_len > 0 {
        let shared_btopt = shared.btopt.get_or_insert_with(|| {
            BtOptShared::new(
                params,
                &shared.ldm_overrides,
                shared.dict_mode == DictMode::Attach,
                shared.dict_params,
            )
        });
        if !shared_btopt.seeded {
            shared_btopt.seed_prefix(
                frame,
                prefix_len,
                params,
                dict_prefix,
                shared.dict_flags.fill_ldm_dict,
            )?;
        }
    }
    if strategy == Strategy::BtOpt
        || strategy == Strategy::BtUltra
        || strategy == Strategy::BtUltra2
    {
        let shared_btopt = shared.btopt.get_or_insert_with(|| {
            BtOptShared::new(
                params,
                &shared.ldm_overrides,
                shared.dict_mode == DictMode::Attach,
                shared.dict_params,
            )
        });
        shared_btopt.enforce_window_low_limit(params, block_start)?;
    }
    if strategy == Strategy::BtOpt || strategy == Strategy::BtUltra {
        let opt_level = if strategy == Strategy::BtUltra { 2 } else { 0 };
        let enable_ldm = shared.enable_ldm;
        let shared_btopt = shared.btopt.get_or_insert_with(|| {
            BtOptShared::new(
                params,
                &shared.ldm_overrides,
                shared.dict_mode == DictMode::Attach,
                shared.dict_params,
            )
        });
        btopt_sequences_frame(
            crate::compress::strategy::btopt_sequences::BtoptFrameInput {
                data: frame,
                block_start,
                block_end,
                params,
                opt_level,
                shared: shared_btopt,
                scratch: &mut shared.matcher,
                enable_ldm,
                external_seqs,
                ldm_overrides: shared.ldm_overrides,
            },
        )?;
        return Ok(true);
    }
    if strategy == Strategy::BtUltra2 {
        let enable_ldm = shared.enable_ldm;
        let shared_btopt = shared.btopt.get_or_insert_with(|| {
            BtOptShared::new(
                params,
                &shared.ldm_overrides,
                shared.dict_mode == DictMode::Attach,
                shared.dict_params,
            )
        });
        btultra2_sequences_frame(
            crate::compress::strategy::btopt_sequences::BtUltra2FrameInput {
                data: frame,
                block_start,
                block_end,
                params,
                shared: shared_btopt,
                scratch: &mut shared.matcher,
                enable_ldm,
                external_seqs,
                ldm_overrides: shared.ldm_overrides,
            },
        )?;
        return Ok(true);
    }
    Ok(false)
}

/// Pipeline context for one block's sequence construction: frame window, block
/// range, per-call matcher scratch, workspace, size cap and the MT external
/// seq store.
pub(crate) struct BlockPipelineCtx<'a> {
    pub frame: &'a [u8],
    pub block_start: usize,
    pub block_end: usize,
    pub params: CParams,
    pub shared: &'a mut FrameShared,
    pub workspace: &'a mut CompressWorkspace,
    pub max_block_size: usize,
    pub external_seqs: Option<&'a mut RawSeqStore>,
}

fn fast_arm(ctx: &mut BlockPipelineCtx<'_>) -> Result<(), Error> {
    let params = ctx.params;
    let prefix_len = ctx.shared.prefix_len;
    let shared = &mut *ctx.shared;
    fast_sequences(
        crate::compress::strategy::fast::FastSegmentInput {
            frame: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            prefix_len,
            params: &params,
            table: &mut shared.matcher.hash_fast,
            state: &mut shared.fast,
            dict_prefix: shared.dict_flags.dict_prefix,
            input_wrap: shared.in_buff_wrap,
        },
        &mut shared.matcher.literals_buf,
        &mut shared.matcher.seqs,
    )
}

fn dfast_arm(ctx: &mut BlockPipelineCtx<'_>) -> Result<(), Error> {
    let params = ctx.params;
    let prefix_len = ctx.shared.prefix_len;
    let shared = &mut *ctx.shared;
    // Plain path: one call per whole block, so `block_start == prefix_len`
    // is the per-block first-block flag (first block of the job starts at
    // `prefix_len` in the frame loop). The probe also needs the entropy
    // tables `finish_compressed` will use for this block.
    let first_block = ctx.block_start == prefix_len;
    double_fast_sequences(
        crate::compress::strategy::double_fast::DoubleFastSegmentInput {
            data: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            prefix_len,
            params: &params,
            long_table: &mut shared.matcher.hash_long,
            small_table: &mut shared.matcher.hash_small,
            shared: &mut shared.dfast,
            max_block_size: ctx.max_block_size,
            entropy: &mut ctx.workspace.entropy,
            seq_scratch: &mut ctx.workspace.sequences,
            probe_body: &mut ctx.workspace.block.probe_body,
            prev_huf: shared.prev_huf.as_ref(),
            prev_fse: &shared.fse,
            flags: crate::compress::strategy::double_fast::DoubleFastSegmentFlags {
                first_block,
                dict_prefix: shared.dict_flags.dict_prefix,
                attach: shared.dict_mode == DictMode::Attach,
            },
            dict_params: shared.dict_params,
            dict_long_table: &mut shared.matcher.dict_long,
            dict_small_table: &mut shared.matcher.dict_small,
            input_wrap: shared.in_buff_wrap,
        },
        &mut shared.matcher.literals_buf,
        &mut shared.matcher.seqs,
    )
}

/// Inputs for one row-based segment dispatch.
pub(crate) struct RowSegmentDispatch<'a> {
    pub strategy: Strategy,
    pub frame: &'a [u8],
    pub start: usize,
    pub end: usize,
    pub prefix_len: usize,
    pub params: &'a CParams,
    pub rep: &'a mut RepStartType,
    pub next_to_update: &'a mut usize,
    pub hash_table: &'a mut Vec<u32>,
    pub tag_table: &'a mut Vec<u8>,
    pub hash_cache: &'a mut [u32; ROW_HASH_CACHE_SIZE],
    pub hash_salt: &'a mut u64,
    pub hash_salt_entropy: &'a mut u32,
    /// `CDict` parameters for the separate `dictMatchState` tables
    /// (attachDict only).
    pub dict_params: Option<&'a CParams>,
    pub dict_hash_table: &'a mut Vec<u32>,
    pub dict_tag_table: &'a mut Vec<u8>,
    pub literals: &'a mut Vec<u8>,
    pub seqs: &'a mut Vec<CompressSeq>,
}

/// Shared row-based segment dispatch (Greedy/Lazy/Lazy2) for the plain
/// path and the LDM wrapper: builds one `RowSegmentInput` and calls the
/// strategy's row entry point. Callers only invoke Greedy/Lazy/Lazy2.
pub(crate) fn dispatch_row_segment(args: RowSegmentDispatch<'_>) -> Result<(), Error> {
    let RowSegmentDispatch {
        strategy,
        frame,
        start,
        end,
        prefix_len,
        params,
        rep,
        next_to_update,
        hash_table,
        tag_table,
        hash_cache,
        hash_salt,
        hash_salt_entropy,
        dict_params,
        dict_hash_table,
        dict_tag_table,
        literals,
        seqs,
    } = args;
    let input = RowSegmentInput {
        frame,
        start,
        end,
        prefix_len,
        rep,
        next_to_update,
        params,
        hash_table,
        tag_table,
        hash_cache,
        hash_salt,
        hash_salt_entropy,
        dict_params,
        dict_hash_table,
        dict_tag_table,
    };
    match strategy {
        Strategy::Greedy => greedy_row_sequences(input, literals, seqs),
        Strategy::Lazy => lazy_row_sequences(input, literals, seqs),
        Strategy::Lazy2 => lazy2_row_sequences(input, literals, seqs),
        _ => unreachable!("btlazy2 is column-only (row matchfinder not supported)"),
    }
}

/// Inputs for one column-based segment dispatch.
pub(crate) struct ColumnSegmentDispatch<'a> {
    pub strategy: Strategy,
    pub frame: &'a [u8],
    pub start: usize,
    pub end: usize,
    pub prefix_len: usize,
    pub params: &'a CParams,
    pub rep: &'a mut RepStartType,
    pub next_to_update: &'a mut usize,
    pub hash_table: &'a mut Vec<u32>,
    pub chain_table: &'a mut Vec<u32>,
    pub dict_params: Option<&'a CParams>,
    pub dict_hash_table: &'a mut Vec<u32>,
    pub dict_chain_table: &'a mut Vec<u32>,
    pub dict_copy: bool,
    pub literals: &'a mut Vec<u8>,
    pub seqs: &'a mut Vec<CompressSeq>,
}

/// Shared column-based segment dispatch (Greedy/Lazy/Lazy2/BtLazy2) for the
/// plain path and the LDM wrapper: builds one `ColumnSegmentInput` and calls
/// the strategy's column entry point. Callers only invoke the four strategies.
pub(crate) fn dispatch_column_segment(args: ColumnSegmentDispatch<'_>) -> Result<(), Error> {
    let ColumnSegmentDispatch {
        strategy,
        frame,
        start,
        end,
        prefix_len,
        params,
        rep,
        next_to_update,
        hash_table,
        chain_table,
        dict_params,
        dict_hash_table,
        dict_chain_table,
        dict_copy,
        literals,
        seqs,
    } = args;
    let input = crate::compress::strategy::ColumnSegmentInput {
        frame,
        start,
        end,
        prefix_len,
        rep,
        next_to_update,
        params,
        hash_table,
        chain_table,
        dict_params,
        dict_hash_table,
        dict_chain_table,
        dict_copy,
    };
    match strategy {
        Strategy::Greedy => greedy_sequences(input, literals, seqs),
        Strategy::Lazy => lazy_sequences(input, literals, seqs),
        Strategy::Lazy2 => lazy2_sequences(input, literals, seqs),
        Strategy::BtLazy2 => btlazy2_sequences(input, literals, seqs),
        _ => unreachable!("caller only invokes greedy/lazy/lazy2/btlazy2"),
    }
}

/// Clamp the table-update position to the window low limit, then limit
/// table updates to the last 384 positions before the block start
/// (C `ZSTD_compressBlock_internal` / `ZSTD_compressSeqStore_singleBlock`).
fn clamp_next_to_update(next_to_update: &mut usize, curr: usize, max_dist: usize) {
    if curr > max_dist {
        let new_low = curr - max_dist;
        if *next_to_update < new_low {
            *next_to_update = new_low;
        }
    }
    if curr > *next_to_update + 384 {
        *next_to_update = curr - 192usize.min(curr - *next_to_update - 384);
    }
}

/// Inputs for the plain-path column dispatch.
struct ColumnDispatchInput<'a> {
    params: CParams,
    matcher: &'a mut crate::workspace::MatchFinderScratch,
    fallback_table: &'a mut Option<HashTable>,
    prefix_len: usize,
    frame: &'a [u8],
    block_start: usize,
    block_end: usize,
    next_to_update: &'a mut usize,
    rep: &'a mut [u32; 3],
    dict_params: Option<&'a CParams>,
    dict_copy: bool,
}

/// Column dispatch for the plain path: the four column strategies go through
/// `dispatch_column_segment`; other strategies fall back to the scaffold scan.
fn column_dispatch(input: ColumnDispatchInput<'_>) -> Result<(), Error> {
    let ColumnDispatchInput {
        params,
        matcher,
        fallback_table,
        prefix_len,
        frame,
        block_start,
        block_end,
        next_to_update: shared_next_to_update,
        rep,
        dict_params,
        dict_copy,
    } = input;
    let strategy = params.strategy;
    match strategy {
        Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2 | Strategy::BtLazy2 => {
            // Absolute frame positions: the strategies seed prefix
            // positions and match against the whole window, not just the block.
            dispatch_column_segment(ColumnSegmentDispatch {
                strategy,
                frame,
                start: block_start,
                end: block_end,
                prefix_len,
                params: &params,
                rep,
                next_to_update: shared_next_to_update,
                hash_table: &mut matcher.hash_table,
                chain_table: &mut matcher.chain_table,
                dict_params,
                dict_hash_table: &mut matcher.dict_hash,
                dict_chain_table: &mut matcher.dict_chain,
                dict_copy,
                literals: &mut matcher.literals_buf,
                seqs: &mut matcher.seqs,
            })
        }
        _ => {
            let table = fallback_table.get_or_insert_with(|| HashTable::new(params.hash_log.get()));
            scan_block_sequences(
                frame,
                block_start,
                block_end,
                table,
                &params,
                &mut matcher.literals_buf,
                &mut matcher.seqs,
            )
        }
    }
}

/// Plain-path dispatch: btopt branch, row or column matchfinder, or the
/// fallback scan. Dictionary prefixes are handled by the strategies' own
/// prefix seeding, not by a separate scaffold.
fn plain_arm(ctx: &mut BlockPipelineCtx<'_>) -> Result<(), Error> {
    if btopt_branch(
        &ctx.params,
        &mut *ctx.shared,
        ctx.frame,
        ctx.block_start,
        ctx.block_end,
        ctx.external_seqs.as_deref_mut(),
    )? {
        return Ok(());
    }
    let params = ctx.params;
    let shared = &mut *ctx.shared;
    // Row-based matchfinder (Greedy/Lazy/Lazy2): absolute frame, absolute
    // seg_start/seg_end, tables persisted per job, rep/next_to_update
    // persisted across blocks (mirrors C matchState). With a CDict path
    // (attach/copy), C overrides `useRowMatchFinder` with the CDict's
    // decision (its shrunk window log), so the main params' decision
    // must not be used.
    let row_enabled = if shared.dict_params.is_some() || shared.dict_mode == DictMode::Copy {
        shared.dict_flags.dict_row_matchfinder
    } else {
        resolve_row_match_finder(None, params.strategy, u32::from(params.window_log.get()))
    };
    if row_enabled
        && matches!(
            params.strategy,
            Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2
        )
    {
        let FrameShared {
            prefix_len,
            matcher,
            row_rep,
            row_next_to_update,
            row_hash_salt,
            row_hash_salt_entropy,
            dict_params,
            ..
        } = shared;
        clamp_next_to_update(
            row_next_to_update,
            ctx.block_start,
            1usize << params.window_log.get(),
        );
        return dispatch_row_segment(RowSegmentDispatch {
            strategy: params.strategy,
            frame: ctx.frame,
            start: ctx.block_start,
            end: ctx.block_end,
            prefix_len: *prefix_len,
            params: &params,
            rep: row_rep,
            next_to_update: row_next_to_update,
            hash_table: &mut matcher.hash_table,
            tag_table: &mut matcher.tag_table,
            hash_cache: &mut matcher.hash_cache,
            hash_salt: row_hash_salt,
            hash_salt_entropy: row_hash_salt_entropy,
            dict_params: dict_params.as_ref(),
            dict_hash_table: &mut matcher.row_dict_hash,
            dict_tag_table: &mut matcher.row_dict_tag,
            literals: &mut matcher.literals_buf,
            seqs: &mut matcher.seqs,
        });
    }
    // Column matchfinder (Greedy/Lazy/Lazy2/BtLazy2): tables, rep and
    // next_to_update persist across blocks (mirrors C matchState), like the
    // row branch above.
    let FrameShared {
        prefix_len,
        matcher,
        fallback_table,
        column_rep,
        column_next_to_update,
        dict_params,
        dict_mode,
        ..
    } = shared;
    clamp_next_to_update(
        column_next_to_update,
        ctx.block_start,
        1usize << params.window_log.get(),
    );
    column_dispatch(ColumnDispatchInput {
        params,
        matcher,
        fallback_table,
        prefix_len: *prefix_len,
        frame: ctx.frame,
        block_start: ctx.block_start,
        block_end: ctx.block_end,
        next_to_update: column_next_to_update,
        rep: column_rep,
        dict_params: dict_params.as_ref(),
        dict_copy: *dict_mode == DictMode::Copy,
    })
}

/// Builds the matching-finding sequences and literals for the block
/// `frame[block_start..block_end]`. Matches may point back into earlier blocks
/// of the same frame (absolute positions).
pub(crate) fn build_sequences(ctx: BlockPipelineCtx<'_>) -> Result<(), Error> {
    let mut ctx = ctx;
    ctx.shared.matcher.clear_outputs();
    // Non-opt LDM path: when the worker is handed a per-job external sequence
    // store (MT multi-job path), consume it instead of re-generating sequences.
    if let Some(seqs) = &mut ctx.external_seqs
        && matches!(
            ctx.params.strategy,
            Strategy::Fast
                | Strategy::DFast
                | Strategy::Greedy
                | Strategy::Lazy
                | Strategy::Lazy2
                | Strategy::BtLazy2
        )
    {
        crate::compress::ldm::ldm_block_compress(crate::compress::ldm::LdmBlockCtx {
            frame: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            params: &ctx.params,
            shared: &mut *ctx.shared,
            workspace: &mut *ctx.workspace,
            max_block_size: ctx.max_block_size,
            external_seqs: seqs,
        })?;
        return Ok(());
    }
    // Single-thread LDM: no per-job external store is handed in, so generate
    // this block's LDM sequences (C `ZSTD_buildSeqStore`) and consume them
    // through the same wrapper.
    if matches!(
        ctx.params.strategy,
        Strategy::Fast
            | Strategy::DFast
            | Strategy::Greedy
            | Strategy::Lazy
            | Strategy::Lazy2
            | Strategy::BtLazy2
    ) && ctx.shared.enable_ldm.unwrap_or_else(|| {
        crate::compress::ldm::resolve_enable_ldm(
            ctx.params.strategy,
            u32::from(ctx.params.window_log.get()),
        )
    }) {
        let mut store = crate::compress::ldm::ldm_store_for_block(
            &mut *ctx.shared,
            ctx.frame,
            ctx.block_start,
            ctx.block_end,
            &ctx.params,
        )?;
        crate::compress::ldm::ldm_block_compress(crate::compress::ldm::LdmBlockCtx {
            frame: ctx.frame,
            block_start: ctx.block_start,
            block_end: ctx.block_end,
            params: &ctx.params,
            shared: &mut *ctx.shared,
            workspace: &mut *ctx.workspace,
            max_block_size: ctx.max_block_size,
            external_seqs: &mut store,
        })?;
        return Ok(());
    }
    match ctx.params.strategy {
        Strategy::Fast => fast_arm(&mut ctx)?,
        Strategy::DFast => dfast_arm(&mut ctx)?,
        _ => plain_arm(&mut ctx)?,
    }
    Ok(())
}
