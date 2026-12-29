use std::num::{NonZeroU8, NonZeroU32};
use std::sync::Arc;

use crate::cancel::CancelCheck;
use crate::compress::frame::{JobBlocksInput, encode_job_blocks_into_out};
use crate::compress::params::{MinMatch, ParamOverrides, params_for_level_and_size};
use crate::error::Error;
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::MAGIC;
use crate::parameters::Strategy;
use crate::workspace::CompressWorkspace;

use super::SUB_CHUNK_SIZE;
use super::encode::MtSaltPool;
use super::ldm::build_serial_ldm_state;
use super::options::{JOBSIZE_MAX, JOBSIZE_MIN, MTOptions, mt_overlap_size, target_job_log};

/// MT multi-job path (in-memory, sequential — used for tier-1 `multithread(1)`
/// and for inputs at or below the 512 KiB job floor).
pub(super) fn multi_job_compress(
    chunk: &[u8],
    opts: &MTOptions,
    cancel: impl CancelCheck + Copy,
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    let mut built = build_mt_jobs(chunk, opts)?;
    run_mt_jobs(chunk, &mut built, opts.level, cancel, salt_pool)
}

/// Job geometry + frame header for the MT path. Callers decide how jobs are
/// dispatched (inline or via a worker executor).
pub(super) struct BuiltJobs<'a> {
    pub(super) header_bytes: Vec<u8>,
    pub(super) jobs: Vec<(usize, usize)>,
    pub(super) overlap_size: usize,
    pub(super) window_log_eff: NonZeroU8,
    pub(super) checksum: bool,
    pub(super) strategy: Option<Strategy>,
    pub(super) target_cblock_size: Option<NonZeroU32>,
    /// Raw dictionary bytes passed to job 0 verbatim (no dictID in the header).
    pub(super) dictionary: Option<&'a [u8]>,
    /// Per-job LDM sequence stores (Stage 6.8.6 5a/5b). Populated only when LDM
    /// is enabled; empty otherwise. Consumed by the worker dispatch.
    pub(super) serial_ldm: Vec<crate::compress::ldm::RawSeqStore>,
    pub(super) hash_log: Option<NonZeroU8>,
    pub(super) chain_log: Option<NonZeroU8>,
    pub(super) search_log: Option<NonZeroU8>,
    pub(super) min_match: Option<MinMatch>,
    pub(super) target_length: Option<u32>,
    pub(super) ldm_hash_log: Option<NonZeroU8>,
    pub(super) ldm_bucket_size_log: Option<NonZeroU8>,
    pub(super) ldm_min_match: Option<u32>,
    pub(super) ldm_hash_rate_log: Option<NonZeroU8>,
    /// Resolved `maxBlockSize` (`0` -> `DEFAULT_MAX_BLOCK_SIZE`).
    pub(super) max_block_size: u32,
}

pub(super) fn build_mt_jobs<'a>(
    chunk: &'a [u8],
    opts: &'a MTOptions,
) -> Result<BuiltJobs<'a>, Error> {
    let total = chunk.len();
    // Mirror ZSTD_getCParamsFromCCtxParams: derive the level defaults, apply the
    // window/strategy overrides together, then adjust once.
    let params = params_for_level_and_size(
        opts.level,
        total as u64,
        opts.window_log,
        opts.strategy,
        0,
        ParamOverrides {
            hash_log: opts.hash_log,
            chain_log: opts.chain_log,
            search_log: opts.search_log,
            min_match: opts.min_match,
            target_length: opts.target_length,
            ldm_hash_log: opts.ldm_hash_log,
            ldm_bucket_size_log: opts.ldm_bucket_size_log,
            ldm_min_match: opts.ldm_min_match,
            ldm_hash_rate_log: opts.ldm_hash_rate_log,
        },
    )?;
    let strategy = params.strategy;
    let window_log_eff = params.window_log;
    let ldm_enabled = opts.enable_ldm.unwrap_or_else(|| {
        crate::compress::ldm::resolve_enable_ldm(strategy, u32::from(window_log_eff.get()))
    });
    let job_log = target_job_log(
        i32::from(window_log_eff.get()),
        params.chain_log.get(),
        strategy,
        ldm_enabled,
    );
    let overlap_size = mt_overlap_size(
        i32::from(window_log_eff.get()),
        strategy,
        ldm_enabled,
        job_log,
        opts.overlap_log,
    );
    let job_size = opts
        .job_size
        .filter(|s| *s != 0)
        .map_or_else(|| 1usize << job_log, |s| s.clamp(JOBSIZE_MIN, JOBSIZE_MAX))
        .max(overlap_size);
    let jobs: Vec<(usize, usize)> = (0..total)
        .step_by(job_size)
        .map(|offset| (offset, job_size.min(total - offset)))
        .collect();
    let window_size = 1u64 << params.window_log.get();
    let single_segment = window_size >= total as u64;
    let header = FrameHeader {
        window_size: if single_segment {
            total as u64
        } else {
            window_size
        },
        single_segment,
        checksum: opts.checksum,
        content_size: Some(opts.pledged_src_size.unwrap_or(total as u64)),
        dict_id: None,
    };
    let mut header_bytes = Vec::new();
    if opts.magicbytes {
        header_bytes.extend_from_slice(&MAGIC);
    }
    write_header(&header, &mut header_bytes)?;
    let serial_ldm = build_serial_ldm_state(chunk, &jobs, opts, &params, job_size)?;
    let max_block_size = if opts.max_block_size == 0 {
        crate::compress::consts::BLOCKSIZE_MAX
    } else {
        opts.max_block_size
    };
    Ok(BuiltJobs {
        header_bytes,
        jobs,
        overlap_size,
        window_log_eff,
        checksum: opts.checksum,
        strategy: opts.strategy,
        target_cblock_size: opts.target_cblock_size,
        dictionary: opts.dictionary.as_deref().filter(|d| !d.is_empty()),
        serial_ldm,
        hash_log: opts.hash_log,
        chain_log: opts.chain_log,
        search_log: opts.search_log,
        min_match: opts.min_match,
        target_length: opts.target_length,
        ldm_hash_log: opts.ldm_hash_log,
        ldm_bucket_size_log: opts.ldm_bucket_size_log,
        ldm_min_match: opts.ldm_min_match,
        ldm_hash_rate_log: opts.ldm_hash_rate_log,
        max_block_size,
    })
}

/// Encodes jobs inline (sequential) and returns the frame bytes.
///
/// Boundary-stop abandon (B.6.2): inline jobs need no join — cancellation
/// is observed only at the check before each job (and per block inside a
/// job), so the loop stops before the next job starts, returns
/// `Err(Error::Cancelled)` without a partial frame, and salt is stored
/// only for jobs that completed. The next call rebuilds `BuiltJobs`.
fn run_mt_jobs(
    chunk: &[u8],
    jobs: &mut BuiltJobs,
    level: i32,
    cancel: impl CancelCheck + Copy,
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    let n_jobs = jobs.jobs.len();
    let mut out = jobs.header_bytes.clone();
    let mut workspace = CompressWorkspace::new();
    let mut blocks = Vec::new();
    for (i, &(offset, len)) in jobs.jobs.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let job_chunk = &chunk[offset..offset + len];
        let prefix = if i == 0 {
            jobs.dictionary.unwrap_or(&[])
        } else {
            &chunk[offset.saturating_sub(jobs.overlap_size)..offset]
        };
        let external_seqs = if jobs.serial_ldm.is_empty() {
            None
        } else {
            Some(&mut jobs.serial_ldm[i])
        };
        let (row_hash_salt, row_hash_salt_entropy) = salt_pool.initial(i);
        encode_job_blocks_into_out(
            JobBlocksInput {
                data: job_chunk,
                prefix,
                level,
                window_log: Some(jobs.window_log_eff),
                sub_chunk_size: Some(SUB_CHUNK_SIZE),
                job_last: i == n_jobs - 1,
                job_first: i == 0,
                cancel,
                strategy: jobs.strategy,
                target_cblock_size: jobs.target_cblock_size,
                hash_log: jobs.hash_log,
                chain_log: jobs.chain_log,
                search_log: jobs.search_log,
                min_match: jobs.min_match,
                target_length: jobs.target_length,
                ldm_hash_log: jobs.ldm_hash_log,
                ldm_bucket_size_log: jobs.ldm_bucket_size_log,
                ldm_min_match: jobs.ldm_min_match,
                ldm_hash_rate_log: jobs.ldm_hash_rate_log,
                max_block_size: jobs.max_block_size,
                external_seqs,
                row_hash_salt,
                row_hash_salt_entropy,
            },
            &mut workspace,
            &mut blocks,
        )?;
        salt_pool.store(
            i,
            (workspace.row_hash_salt, workspace.row_hash_salt_entropy),
        );
        out.extend_from_slice(&blocks);
    }
    if jobs.checksum {
        crate::format::checksum::write_checksum(crate::format::checksum::checksum(chunk), &mut out);
    }
    Ok(out)
}
