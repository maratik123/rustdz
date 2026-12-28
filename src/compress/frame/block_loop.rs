// Block iteration: `run()` dispatches the block loop.

use super::core::{BlockWork, FrameCoreInput, encode_blocks};
use super::settings::ResolvedFrame;
use crate::cancel::CancelCheck;
use crate::common::REP_START;
use crate::compress::block::{FrameShared, encode_raw_block};
use crate::compress::ldm::RawSeqStore;
use crate::compress::params::resolve_row_match_finder;
use crate::compress::strategy::row::advance_hash_salt;
use crate::error::Error;
use crate::workspace::CompressWorkspace;

/// Execution stage: dispatches the block loop into `out` and appends the
/// trailing empty raw block for empty frames. `out` is cleared by the caller.
pub(crate) fn run<C: CancelCheck>(
    input: FrameCoreInput<'_, C>,
    resolved: &ResolvedFrame,
    workspace: &mut CompressWorkspace,
    out: &mut Vec<u8>,
    external_seqs: Option<&mut RawSeqStore>,
) -> Result<(), Error> {
    let FrameCoreInput {
        data,
        settings,
        sub_chunk_size,
        job_last,
        job_first,
        cancel,
        ..
    } = input;
    let window: &[u8] = if resolved.full.is_empty() {
        data
    } else {
        &resolved.full
    };
    let prefix_len = resolved.prefix_len;
    let rep = if job_first { REP_START } else { [0, 0, 0] };
    // C `ZSTD_reset_matchState` advances the row hash salt only when the
    // row matchfinder is used for this job, from the previous salt and
    // the accumulated entropy; the entropy itself is never cleared.
    let row_enabled = resolve_row_match_finder(
        None,
        resolved.params.strategy,
        u32::from(resolved.params.window_log.get()),
    );
    let row_hash_salt = if resolved.dict_copy {
        // `ZSTD_resetCCtx_byCopyingCDict` restores the CDict salt (`0`),
        // discarding the advanced `CCtx` salt for this job.
        0
    } else if row_enabled {
        advance_hash_salt(workspace.row_hash_salt, workspace.row_hash_salt_entropy)
    } else {
        workspace.row_hash_salt
    };
    let mut shared = FrameShared {
        prefix_len,
        attach_dict: resolved.attach_dict,
        dict_params: resolved.dict_params,
        dict_row_matchfinder: resolved.dict_row_matchfinder,
        dict_copy: resolved.dict_copy,
        fill_ldm_dict: resolved.fill_ldm_dict,
        dict_prefix: job_first && prefix_len > 0,
        enable_ldm: settings.enable_ldm,
        prev_rep: rep,
        ldm_rep: rep,
        ldm_next_to_update: prefix_len,
        row_rep: rep,
        row_next_to_update: prefix_len,
        column_rep: rep,
        column_next_to_update: prefix_len,
        row_hash_salt,
        row_hash_salt_entropy: workspace.row_hash_salt_entropy,
        ldm_overrides: crate::compress::ldm::LdmOverrides {
            hash_log: settings.ldm_hash_log,
            bucket_size_log: settings.ldm_bucket_size_log,
            min_match: settings.ldm_min_match,
            hash_rate_log: settings.ldm_hash_rate_log,
        },
        ..FrameShared::default()
    };
    let mut work = BlockWork {
        window,
        prefix_len: resolved.prefix_len,
        block_size_max: resolved.block_size_max,
        target: resolved.target,
        sub_chunk_size,
        job_last,
        job_first,
        fh_size: resolved.fh_size,
        params: resolved.params,
        shared: &mut shared,
        workspace,
        out: &mut *out,
        cancel,
        external_seqs,
    };
    encode_blocks(&mut work)?;
    drop(work);
    // Persist the advanced salt and the accumulated entropy for the next
    // job on this `CCtx` (reused workspace), as in C `matchState`.
    workspace.row_hash_salt = shared.row_hash_salt;
    workspace.row_hash_salt_entropy = shared.row_hash_salt_entropy;
    if out.is_empty() {
        // C reference: an empty frame emits a single last empty raw block
        // (ZSTD_writeEpilogue).
        out.extend_from_slice(&encode_raw_block(&[], true));
    }
    Ok(())
}
