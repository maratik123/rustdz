//! Multi-job MT path (Phase 6.8.3b).
//!
//! ZSTDMT-style single-frame compression. Inputs at or below the 512 KiB
//! job floor never engage the MT path in the C reference (`nbWorkers` is
//! forced to 0 and the output is produced by plain single-thread compression),
//! so this module reproduces that: such inputs go through the existing
//! single-thread frame encoder.
//!
//! Larger inputs are encoded as a multi-job MT stream (in-memory, sequential —
//! parallel dispatch is 6.8.4): the input is split into jobs of
//! `jobSize = 2^max(20, windowLog + 2)` (capped by `ZSTDMT_JOBLOG_MAX`, floored
//! at the overlap size — `ZSTDMT_computeTargetJobLog` + `targetSectionSize >=
//! targetPrefixSize`, non-LDM), each job re-encodes its chunk with the tail
//! `overlapSize = windowSize >> (9 - overlapLog_default)` bytes of the
//! previous job as the prefix window, and every job emits a flush block
//! (`Last_Block = 0`) except the last one, which emits a frame-ending block
//! (`Last_Block = 1`). The frame header is written once for the full chunk;
//! checksum disabled by default (checksumFlag default is 0).
//!
//! Each job's chunk is encoded in 512 KiB sub-chunks (C reference worker:
//! 4 * `ZSTD_BLOCKSIZE_MAX`), producing a flush block at each sub-chunk boundary.

#[cfg(feature = "parallel")]
use std::sync::Arc;

use crate::cancel::CancelCheck;
#[cfg(feature = "parallel")]
use crate::cancel::CancelFlag;
use crate::error::Error;
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::MAGIC;
#[cfg(feature = "parallel")]
use crate::parallel::BlockExecutor;
#[cfg(feature = "rayon")]
use crate::parallel::RayonExecutor;
#[cfg(all(feature = "parallel", not(feature = "rayon")))]
use crate::parallel::SequentialExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::queue::RingBuffer;
use crate::parameters::Strategy;
use core::num::NonZeroU8;
use core::num::NonZeroU32;
use core::num::NonZeroUsize;

use super::frame::{
    FrameSettings, JobBlocksInput, encode_frame_with_settings, encode_frame_with_window,
    encode_job_blocks_into_out,
};
use super::params::params_for_level_and_size;
use crate::dict::DictState;
use crate::workspace::CompressWorkspace;

/// C reference `ZSTDMT_JOBSIZE_MIN`: explicit-size floor for jobSize.
const JOBSIZE_MIN: usize = 512 * 1024;

/// C reference `ZSTDMT_JOBLOG_MAX`: 1 GiB on 64-bit, 256 MiB on 32-bit.
const JOBLOG_MAX: u32 = if cfg!(target_pointer_width = "64") {
    30
} else {
    28
};

/// C reference `ZSTDMT_computeTargetJobLog` (non-LDM): `MAX(20, windowLog + 2)`,
/// capped by `ZSTDMT_JOBLOG_MAX`.
const fn target_job_log(window_log: i32) -> u32 {
    let log = window_log.saturating_add(2);
    let log = if log < 20 { 20 } else { log };
    if log.cast_unsigned() > JOBLOG_MAX {
        JOBLOG_MAX
    } else {
        log.cast_unsigned()
    }
}

/// C reference `ZSTDMT_computeTargetJobSize`: 2^jobLog (non-LDM, no LDM).
pub(crate) const fn mt_job_size(window_log: i32) -> usize {
    1usize << target_job_log(window_log)
}

/// C reference `ZSTDMT_overlapLog_default` (strategy-dependent, no explicit override).
const fn mt_overlap_log_default(strategy: Strategy) -> i32 {
    match strategy {
        Strategy::BtUltra2 => 9,
        Strategy::BtUltra | Strategy::BtOpt => 8,
        Strategy::BtLazy2 | Strategy::Lazy2 => 7,
        _ => 6,
    }
}

/// C reference `ZSTDMT_computeOverlapSize` (non-LDM): `windowSize >> (9 - overlapLog)`.
/// Returns 0 when overlapRLog >= 8 (C: ovLog = 0) or windowLog - overlapRLog <= 0.
pub(crate) const fn mt_overlap_size(window_log: i32, strategy: Strategy) -> usize {
    let overlap_log = mt_overlap_log_default(strategy);
    let overlap_r_log = 9 - overlap_log;
    if overlap_r_log >= 8 {
        return 0;
    }
    let ov_log = window_log - overlap_r_log;
    if ov_log <= 0 {
        return 0;
    }
    1usize << ov_log.cast_unsigned()
}

/// C reference worker frame chunk size (4 * `ZSTD_BLOCKSIZE_MAX`): sub-chunk
/// granularity for a job's block writes.
const SUB_CHUNK_SIZE: NonZeroUsize = NonZeroUsize::new(4 * 131_072).unwrap();

/// Encodes `chunk` as a single-frame MT job.
///
/// Resolves the `-T0` default (`available_parallelism`) to a non-zero worker count.
pub(crate) fn resolve_worker_count() -> NonZeroU32 {
    let n = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    NonZeroU32::new(u32::try_from(n).unwrap_or(u32::MAX)).unwrap_or(NonZeroU32::MIN)
}

/// The MT path produces the plain default frame (magic bytes optional, raw
/// dictionary support, strategy/target-cblock-size/pledged-src-size support).
/// The only unsupported knob is LDM, which is rejected here.
pub(crate) const fn check_mt_settings(
    _dictionary_set: bool,
    _checksum: bool,
    enable_ldm: Option<bool>,
) -> Result<(), Error> {
    if enable_ldm.is_some() {
        return Err(Error::InvalidArgument(
            "multithread not supported with long-distance matching",
        ));
    }
    Ok(())
}

/// `window_log <= 0` selects the C default. For inputs at or below the 512 KiB
/// Job-level options shared by the sequential and parallel MT paths.
pub(crate) struct MTOptions {
    pub(crate) window_log: Option<NonZeroU8>,
    pub(crate) level: i32,
    pub(crate) checksum: bool,
    pub(crate) magicbytes: bool,
    pub(crate) target_cblock_size: Option<NonZeroU32>,
    pub(crate) strategy: Option<Strategy>,
    pub(crate) pledged_src_size: Option<u64>,
    /// Raw dictionary bytes (verbatim prefix for job 0; no dictID in the
    /// header, matching C: a raw dictionary gets dictID 0).
    pub(crate) dictionary: Option<Vec<u8>>,
}

/// job floor (`<= JOBSIZE_MIN`) this delegates verbatim to the plain single-thread
/// path (as in the C reference: nbWorkers is set to 0 and MT never engages).
///
/// # Errors
///
/// Returns the underlying encoder error.
pub(crate) fn compress_mt_single_job(
    chunk: &[u8],
    opts: &MTOptions,
    cancel: impl CancelCheck + Copy,
) -> Result<Vec<u8>, Error> {
    if chunk.len() <= JOBSIZE_MIN {
        if let Some(dict) = opts.dictionary.as_deref() {
            let dictionary =
                (!dict.is_empty()).then_some(DictState::Raw(std::borrow::Cow::Borrowed(dict)));
            let settings = FrameSettings {
                block_size_max: super::block::DEFAULT_MAX_BLOCK_SIZE,
                magicbytes: opts.magicbytes,
                content_size: Some(chunk.len() as u64),
                dictionary,
                include_dictid: true,
                enable_ldm: None,
                target_cblock_size: None,
                dict_id: None,
                strategy: None,
            };
            return encode_frame_with_settings(
                chunk,
                opts.checksum,
                opts.level,
                opts.window_log,
                &settings,
                cancel,
            );
        }
        return encode_frame_with_window(
            chunk,
            opts.checksum,
            opts.level,
            opts.window_log,
            opts.magicbytes,
            cancel,
        );
    }
    multi_job_compress(chunk, opts, cancel)
}

/// MT multi-job path (in-memory, sequential — used for tier-1 `multithread(1)`
/// and for inputs at or below the 512 KiB job floor).
fn multi_job_compress(
    chunk: &[u8],
    opts: &MTOptions,
    cancel: impl CancelCheck + Copy,
) -> Result<Vec<u8>, Error> {
    let built = build_mt_jobs(chunk, opts)?;
    run_mt_jobs(chunk, &built, opts.level, cancel)
}

/// Extracts raw dictionary bytes from a `DictState` for the MT path (only
/// a raw dictionary is supported; prepared dictionaries are rejected).
pub(crate) fn raw_dictionary_bytes(
    state: Option<&DictState<'_>>,
) -> Result<Option<Vec<u8>>, Error> {
    match state {
        None => Ok(None),
        Some(DictState::Raw(b)) => {
            if b.is_empty() {
                Ok(None)
            } else {
                Ok(Some(b.to_vec()))
            }
        }
        Some(DictState::Prepared(_) | DictState::DecoderPrepared(_)) => Err(
            Error::InvalidArgument("multithread not supported with prepared dictionary"),
        ),
    }
}

/// Job geometry + frame header for the MT path. Callers decide how jobs are
/// dispatched (inline or via a worker executor).
struct BuiltJobs<'a> {
    header_bytes: Vec<u8>,
    jobs: Vec<(usize, usize)>,
    overlap_size: usize,
    window_log_eff: NonZeroU8,
    checksum: bool,
    strategy: Option<Strategy>,
    target_cblock_size: Option<NonZeroU32>,
    /// Raw dictionary bytes passed to job 0 verbatim (no dictID in the header).
    dictionary: Option<&'a [u8]>,
}

fn build_mt_jobs<'a>(chunk: &'a [u8], opts: &'a MTOptions) -> Result<BuiltJobs<'a>, Error> {
    let total = chunk.len();
    // Mirror ZSTD_getCParamsFromCCtxParams: derive the level defaults, apply the
    // window/strategy overrides together, then adjust once.
    let params =
        params_for_level_and_size(opts.level, total as u64, opts.window_log, opts.strategy, 0)?;
    let strategy = params.strategy;
    let window_log_eff = params.window_log;
    let overlap_size = mt_overlap_size(i32::from(window_log_eff.get()), strategy);
    let job_size = mt_job_size(i32::from(window_log_eff.get())).max(overlap_size);
    let mut jobs: Vec<(usize, usize)> = Vec::new();
    let mut offset = 0usize;
    while offset < total {
        let len = job_size.min(total - offset);
        jobs.push((offset, len));
        offset += len;
    }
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
    Ok(BuiltJobs {
        header_bytes,
        jobs,
        overlap_size,
        window_log_eff,
        checksum: opts.checksum,
        strategy: opts.strategy,
        target_cblock_size: opts.target_cblock_size,
        dictionary: opts.dictionary.as_deref().filter(|d| !d.is_empty()),
    })
}

/// Encodes jobs inline (sequential) and returns the frame bytes.
fn run_mt_jobs(
    chunk: &[u8],
    jobs: &BuiltJobs,
    level: i32,
    cancel: impl CancelCheck + Copy,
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
            },
            &mut workspace,
            &mut blocks,
        )?;
        out.extend_from_slice(&blocks);
    }
    if jobs.checksum {
        crate::format::checksum::write_checksum(crate::format::checksum::checksum(chunk), &mut out);
    }
    Ok(out)
}

/// MT dispatch via a worker executor (`parallel` feature). Jobs are dispatched
/// in order and their outputs are assembled in the same order; the frame header
/// is built once up front. `nb_workers == 1` never takes this path (tier 1 is
/// byte-exact sequential); tier 3 uses it with the resolved executor.
#[cfg(feature = "parallel")]
fn compress_mt_parallel(
    chunk: &[u8],
    level: i32,
    built: &BuiltJobs,
    cancel: &Arc<CancelFlag>,
    executor: Arc<dyn BlockExecutor>,
    custom_executor: bool,
) -> Result<Vec<u8>, Error> {
    let jobs = &built.jobs;
    let overlap_size = built.overlap_size;
    let encode_window_log = built.window_log_eff;
    let job_strategy = built.strategy;
    let job_target_cblock = built.target_cblock_size;
    let n_jobs = jobs.len();
    let ring = RingBuffer::with_cancel_flag(executor, Arc::clone(cancel));
    let mut handles: Vec<usize> = Vec::with_capacity(n_jobs);
    // Custom executors may run the job later on spawned threads, so jobs must
    // own their captured data (one Arc<[u8]> per frame; jobs share it).
    // The default executors run jobs synchronously inside the call, so jobs
    // there borrow the source bytes directly (no input-byte copies).
    let owned = custom_executor.then(|| Arc::<[u8]>::from(chunk));
    let owned_dict = if custom_executor {
        built.dictionary.map(Arc::<[u8]>::from)
    } else {
        None
    };
    for (i, &(offset, len)) in jobs.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let job_last = i == n_jobs - 1;
        let job_first = i == 0;
        let cancel_arc = Arc::clone(cancel);
        let Some(handle) = ring.wait_free_slot_sync() else {
            return Err(Error::Cancelled);
        };
        if let Some(owned_chunk) = owned.as_ref() {
            let prefix_len = if i == 0 { 0 } else { overlap_size.min(offset) };
            let owned_chunk = Arc::clone(owned_chunk);
            let owned_dict_inner = owned_dict.as_ref().map(Arc::clone);
            ring.dispatch_pooled(handle, move |workspace, _, out| {
                let job_chunk = &owned_chunk[offset..offset + len];
                let prefix = if i == 0 {
                    owned_dict_inner.as_deref().unwrap_or(&[][..])
                } else {
                    &owned_chunk[offset - prefix_len..offset]
                };
                encode_job_blocks_into_out(
                    JobBlocksInput {
                        data: job_chunk,
                        prefix,
                        level,
                        window_log: Some(encode_window_log),
                        sub_chunk_size: Some(SUB_CHUNK_SIZE),
                        job_last,
                        job_first,
                        cancel: &cancel_arc,
                        strategy: job_strategy,
                        target_cblock_size: job_target_cblock,
                    },
                    workspace,
                    out,
                )
            });
        } else {
            let job_chunk = &chunk[offset..offset + len];
            let prefix = if i == 0 {
                built.dictionary.unwrap_or(&[][..])
            } else {
                &chunk[offset.saturating_sub(overlap_size)..offset]
            };
            ring.dispatch_pooled_scoped(handle, move |workspace, _, out| {
                encode_job_blocks_into_out(
                    JobBlocksInput {
                        data: job_chunk,
                        prefix,
                        level,
                        window_log: Some(encode_window_log),
                        sub_chunk_size: Some(SUB_CHUNK_SIZE),
                        job_last,
                        job_first,
                        cancel: &cancel_arc,
                        strategy: job_strategy,
                        target_cblock_size: job_target_cblock,
                    },
                    workspace,
                    out,
                )
            });
        }
        handles.push(handle);
    }
    let mut out = built.header_bytes.clone();
    for &handle in &handles {
        let bytes = ring.wait_ready_sync(handle)?;
        out.extend_from_slice(&bytes);
        drop(bytes);
        ring.release_slot(handle);
    }
    if built.checksum {
        crate::format::checksum::write_checksum(crate::format::checksum::checksum(chunk), &mut out);
    }
    Ok(out)
}

/// Sequential MT emission for tier-1/3 in non-`parallel` builds (and tier 1 in
/// every build): identical slicing, no executor.
#[cfg(not(feature = "parallel"))]
pub(crate) fn mt_encode(
    chunk: &[u8],
    opts: &MTOptions,
    _nb_workers: u32,
    cancel: impl CancelCheck + Copy,
) -> Result<Vec<u8>, Error> {
    compress_mt_single_job(chunk, opts, cancel)
}

#[cfg(feature = "parallel")]
fn default_executor() -> Arc<dyn BlockExecutor> {
    #[cfg(feature = "rayon")]
    return Arc::new(RayonExecutor);
    #[cfg(not(feature = "rayon"))]
    Arc::new(SequentialExecutor)
}

/// Encodes `chunk` through the MT path. `nb_workers == 1` always uses
/// sequential dispatch (byte-exact with the `-T1` fixtures); `nb_workers`
/// of 0 or > 1 uses the resolved executor (custom from `with_executor` when
/// set, else `RayonExecutor` under `rayon`, else `SequentialExecutor`) with
/// the same MT-slicing.
#[cfg(feature = "parallel")]
pub(crate) fn mt_encode(
    chunk: &[u8],
    opts: &MTOptions,
    nb_workers: u32,
    custom: Option<&Arc<dyn BlockExecutor>>,
    cancel: &Arc<CancelFlag>,
) -> Result<Vec<u8>, Error> {
    if nb_workers == 1 || chunk.len() <= JOBSIZE_MIN {
        return compress_mt_single_job(chunk, opts, cancel);
    }
    let custom_executor = custom.is_some();
    let executor = custom.map_or_else(default_executor, Clone::clone);
    let built = build_mt_jobs(chunk, opts)?;
    compress_mt_parallel(chunk, opts.level, &built, cancel, executor, custom_executor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::NeverCancelled;
    use crate::compress::parity_fixtures::{
        fill_deterministic, fill_deterministic_with, fill_text2,
    };
    use rand_core::SeedableRng;
    use rand_xoshiro::SplitMix64;

    fn mt_fixture_path(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/mt")
            .join(name)
    }

    #[test]
    fn empty_frame_byte_exact() {
        let golden = std::fs::read(mt_fixture_path("mt-empty-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &[],
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn small_frame_byte_exact() {
        // Small fixture: 100 KiB, generated as the first deterministic fill
        // in a fresh 0x5EED PRNG.
        let data = fill_deterministic(100 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-small-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn single_job_frame_byte_exact() {
        // Single-job fixture: 512 KiB, generated as the second deterministic
        // fill in a shared PRNG that already advanced over the small fixture
        // (see tests/data/scripts/generate-mt.sh).
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let data = fill_deterministic_with(&mut rng, 512 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-single-job-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn multi_job_l3_frame_byte_exact() {
        // Multi-job fixture: 1536 KiB, generated after the small+single fills
        // (see tests/data/scripts/generate-mt.sh order: small, single, l3, text, l1, l19).
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-multi-job-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn multi_job_l1_frame_byte_exact() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let _l3 = fill_deterministic_with(&mut rng, 1536 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-multi-job-l1-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 1,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn multi_job_l19_frame_byte_exact() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let _l3 = fill_deterministic_with(&mut rng, 1536 * 1024);
        let _l1 = fill_deterministic_with(&mut rng, 1536 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-multi-job-l19-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 19,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn text_2mb_frame_byte_exact() {
        // Text fixture: 2 MiB, generated via fill_text2 (no PRNG consumption).
        let data = fill_text2(2 * 1024 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-text-l3-2mb-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: None,
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn empty_frame_with_checksum_byte_exact() {
        let golden =
            std::fs::read(mt_fixture_path("mt-empty-with-checksum-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &[],
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: true,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn multi_job_with_checksum_byte_exact() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden =
            std::fs::read(mt_fixture_path("mt-multi-job-with-checksum-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: true,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn checksum_flag_in_header_and_tail() {
        let data = fill_deterministic(100 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-small-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: true,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        // header checksum flag (bit 2 of descriptor, offset 4)
        assert!(crate::format::checksum::checksum_flag(ours[4]));
        // trailing 4-byte checksum verifies against FULL uncompressed data
        let expected = crate::format::checksum::checksum(&data);
        let tail = &ours[ours.len() - 4..];
        assert_eq!(
            crate::format::checksum::parse_checksum(tail).unwrap(),
            expected
        );
        assert!(crate::format::checksum::verify_checksum(&data, expected).is_ok());
        // non-checksum frame is the reference shape (no checksum flag / tail)
        assert!(!crate::format::checksum::checksum_flag(golden[4]));
    }

    #[test]
    fn empty_frame_magicless_byte_exact() {
        let golden = std::fs::read(mt_fixture_path("mt-empty-magicless-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &[],
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: false,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
        assert!(!ours.starts_with(&MAGIC));
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn multi_job_magicless_byte_exact() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden =
            std::fs::read(mt_fixture_path("mt-multi-job-magicless-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: false,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
        assert!(!ours.starts_with(&MAGIC));
    }

    #[test]
    fn single_job_magicless_decodes_to_original() {
        let data = fill_deterministic(100 * 1024);
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: false,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert!(!ours.starts_with(&MAGIC));
        let decoded = crate::bulk::decompress(&ours, data.len()).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn empty_frame_magicless_header_still_valid() {
        let ours = compress_mt_single_job(
            &[],
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: false,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        // no magic prefix; frame header still written (descriptor byte 0)
        assert!(ours.len() >= 2);
        assert_eq!(ours[0] & 0x20, 0x20); // single_segment flag
        let decoded = crate::bulk::decompress(&ours, 0).unwrap();
        assert_eq!(decoded, []);
    }

    #[test]
    fn multi_job_strategy_override_byte_exact() {
        // Fixture: fresh RNG single fill (see target/gen-strategy-fixtures.sh),
        // encoded with strategy BtUltra2 (override; overlap size derived from the override).
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-multi-job-strategy-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: Some(Strategy::BtUltra2),
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn multi_job_target_cblock_size_byte_exact() {
        // Multi-job fixture: 1536 KiB, generated after the strategy fixture fill
        // (see target/gen-strategy-fixtures.sh: main runs the strategy fixture first,
        // then the targetcblock fixture, both input_kind 4 — one 4 KiB block each).
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _strategy = fill_deterministic_with(&mut rng, 1536 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden =
            std::fs::read(mt_fixture_path("mt-multi-job-targetcblock-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: Some(NonZeroU32::new(65536).unwrap()),
                strategy: None,
                pledged_src_size: None,
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn pledged_src_size_sets_header_content_size() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let ours = compress_mt_single_job(
            &data,
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: None,
                strategy: None,
                pledged_src_size: Some(data.len() as u64),
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        let header = crate::format::header::parse::parse_header(&ours[4..])
            .unwrap()
            .0;
        assert_eq!(header.content_size, Some(data.len() as u64));
        let decoded = crate::bulk::decompress(&ours, data.len()).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn empty_with_strategy_and_pledged_no_errors() {
        let ours = compress_mt_single_job(
            &[],
            &MTOptions {
                window_log: Some(NonZeroU8::new(17).unwrap()),
                level: 3,
                checksum: false,
                magicbytes: true,
                target_cblock_size: Some(NonZeroU32::new(65536).unwrap()),
                strategy: Some(Strategy::BtUltra2),
                pledged_src_size: Some(0),
                dictionary: None,
            },
            NeverCancelled,
        )
        .unwrap();
        let decoded = crate::bulk::decompress(&ours, 0).unwrap();
        assert_eq!(decoded, Vec::<u8>::new());
    }

    #[test]
    fn job_size_and_overlap_log_values() {
        assert_eq!(mt_job_size(17), 1 << 20);
        assert_eq!(mt_job_size(21), 1 << 23);
        assert_eq!(mt_overlap_log_default(Strategy::Fast), 6);
        assert_eq!(mt_overlap_log_default(Strategy::DFast), 6);
        assert_eq!(mt_overlap_log_default(Strategy::Lazy), 6);
        assert_eq!(mt_overlap_log_default(Strategy::Lazy2), 7);
        assert_eq!(mt_overlap_log_default(Strategy::BtLazy2), 7);
        assert_eq!(mt_overlap_log_default(Strategy::BtOpt), 8);
        assert_eq!(mt_overlap_log_default(Strategy::BtUltra), 8);
        assert_eq!(mt_overlap_log_default(Strategy::BtUltra2), 9);
        assert_eq!(mt_overlap_size(17, Strategy::Fast), 1 << (17 - 3));
        assert_eq!(mt_overlap_size(17, Strategy::BtUltra2), 1 << 17);
    }
}
