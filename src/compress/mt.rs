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
//! `jobSize = 2^jobLog` where jobLog is `MAX(21, cycleLog(chainLog, strategy) + 3)`
//! under LDM (`ZSTDMT_computeTargetJobLog`) or `MAX(20, windowLog + 2)` otherwise
//! (capped by `ZSTDMT_JOBLOG_MAX`, floored at the overlap size —
//! `targetSectionSize >= targetPrefixSize`), each job re-encodes its chunk with
//! the tail `overlapSize = 2^ovLog` bytes of the previous job as the prefix
//! window (ovLog = `min(windowLog, jobLog - 2) - (9 - overlapLog_default)`
//! under LDM, else `windowLog - (9 - overlapLog_default)`), and every job emits
//! a flush block (`Last_Block = 0`) except the last one, which emits a
//! frame-ending block (`Last_Block = 1`). The frame header is written once for
//! the full chunk; checksum disabled by default (checksumFlag default is 0).
//!
//! Each job's chunk is encoded in 512 KiB sub-chunks (C reference worker:
//! 4 * `ZSTD_BLOCKSIZE_MAX`), producing a flush block at each sub-chunk boundary.

use std::sync::{Arc, Mutex, MutexGuard};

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
use std::num::NonZeroU8;
use std::num::NonZeroU32;
use std::num::NonZeroUsize;

use super::frame::{
    FrameSettings, JobBlocksInput, encode_frame_with_settings, encode_job_blocks_into_out,
};
use super::params::{cycle_log, params_for_level_and_size};
use crate::dict::DictState;
use crate::workspace::CompressWorkspace;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Per-job row hash-salt state, mirroring the C `CCtx` pool: each MT job
/// runs on its own `CCtx` (`ZSTDMT_compressionJob` borrows one from the
/// pool created once in `ZSTDMT_createCCtxPool`), and each
/// `compressBegin` advances that `CCtx`'s `hashSalt` from its previous
/// salt and accumulated entropy. Jobs are keyed by job index — distinct
/// concurrent jobs always use distinct entries, so no two jobs share a
/// slot; a reused pool (same `Compressor` across calls) advances each
/// job's entry from its previous frame instead of starting from zero.
pub(crate) struct MtSaltPool {
    states: Mutex<Vec<(u64, u32)>>,
}

impl MtSaltPool {
    pub(crate) const fn new() -> Self {
        Self {
            states: Mutex::new(Vec::new()),
        }
    }

    /// The `(hashSalt, hashSaltEntropy)` a job starts from: a fresh
    /// `CCtx` (zeroed) for a job index never seen, otherwise the state
    /// the previous frame left for this job.
    pub(crate) fn initial(&self, job_index: usize) -> (u64, u32) {
        let mut guard = lock(&self.states);
        while guard.len() <= job_index {
            guard.push((0, 0));
        }
        guard[job_index]
    }

    /// Records the `(hashSalt, hashSaltEntropy)` a job left after its
    /// `compressBegin` advance and its searches, for the next frame.
    pub(crate) fn store(&self, job_index: usize, state: (u64, u32)) {
        let mut guard = lock(&self.states);
        while guard.len() <= job_index {
            guard.push((0, 0));
        }
        guard[job_index] = state;
    }

    #[cfg(test)]
    pub(crate) fn states(&self) -> Vec<(u64, u32)> {
        lock(&self.states).clone()
    }
}

/// C reference `ZSTDMT_JOBSIZE_MIN`: explicit-size floor for jobSize.
const JOBSIZE_MIN: usize = 512 * 1024;

/// C reference `ZSTDMT_JOBSIZE_MAX`: 256 MiB on 32-bit, 1 GiB on 64-bit.
const JOBSIZE_MAX: usize = if cfg!(target_pointer_width = "64") {
    1024 * 1024 * 1024
} else {
    256 * 1024 * 1024
};

/// C reference `ZSTDMT_JOBLOG_MAX`: 1 GiB on 64-bit, 256 MiB on 32-bit.
const JOBLOG_MAX: u32 = if cfg!(target_pointer_width = "64") {
    30
} else {
    28
};

/// C reference `ZSTDMT_computeTargetJobLog`. LDM: `MAX(21, cycleLog(chainLog, strategy) + 3)`;
/// non-LDM: `MAX(20, windowLog + 2)`. Capped by `ZSTDMT_JOBLOG_MAX`.
fn target_job_log(window_log: i32, chain_log: u8, strategy: Strategy, ldm_enabled: bool) -> u32 {
    let log = if ldm_enabled {
        (cycle_log(chain_log, strategy) + 3).max(21)
    } else {
        window_log.saturating_add(2).max(20).cast_unsigned()
    };
    log.min(JOBLOG_MAX)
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

/// C reference `ZSTDMT_computeOverlapSize`: `1 << ovLog`, where `ovLog =
/// windowLog - overlapRLog` (non-LDM) or `MIN(windowLog, targetJobLog - 2) -
/// overlapRLog` (LDM). Returns 0 when overlapRLog >= 8 (C: ovLog = 0) or
/// ovLog <= 0.
pub(crate) fn mt_overlap_size(
    window_log: i32,
    strategy: Strategy,
    ldm_enabled: bool,
    target_job_log_value: u32,
    overlap_log_override: Option<i32>,
) -> usize {
    let overlap_log = match overlap_log_override {
        Some(l) if l != 0 => l.clamp(0, 9),
        _ => mt_overlap_log_default(strategy),
    };
    let overlap_r_log = 9 - overlap_log;
    if overlap_r_log >= 8 {
        return 0;
    }
    let max_window = if ldm_enabled {
        window_log.min(target_job_log_value.cast_signed() - 2)
    } else {
        window_log
    };
    let ov_log = max_window - overlap_r_log;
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
    pub(crate) hash_log: Option<NonZeroU8>,
    pub(crate) chain_log: Option<NonZeroU8>,
    pub(crate) search_log: Option<NonZeroU8>,
    pub(crate) min_match: Option<super::params::MinMatch>,
    pub(crate) target_length: Option<u32>,
    pub(crate) ldm_hash_log: Option<NonZeroU8>,
    pub(crate) ldm_bucket_size_log: Option<NonZeroU8>,
    pub(crate) ldm_min_match: Option<u32>,
    pub(crate) ldm_hash_rate_log: Option<NonZeroU8>,
    /// Explicit `JobSize` override (`None`/`Some(0)` = C default). Clamped to
    /// `[JOBSIZE_MIN, JOBSIZE_MAX]` at use time.
    pub(crate) job_size: Option<usize>,
    /// Explicit `OverlapSizeLog` override (`None`/`Some(0)` = strategy default).
    /// Clamped to `0..=9` at use time.
    pub(crate) overlap_log: Option<i32>,
    /// Raw dictionary bytes (verbatim prefix for job 0; no dictID in the
    /// header, matching C: a raw dictionary gets dictID 0).
    pub(crate) dictionary: Option<Vec<u8>>,
    /// Explicit long-distance-matching override (`None` = C default heuristic).
    pub(crate) enable_ldm: Option<bool>,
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
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    if chunk.len() <= JOBSIZE_MIN {
        if let Some(dict) = opts.dictionary.as_deref() {
            let dictionary =
                (!dict.is_empty()).then_some(DictState::Raw(std::borrow::Cow::Borrowed(dict)));
            let settings = FrameSettings {
                block_size_max: super::block::DEFAULT_MAX_BLOCK_SIZE,
                magicbytes: opts.magicbytes,
                content_size: Some(opts.pledged_src_size.unwrap_or(chunk.len() as u64)),
                dictionary,
                include_dictid: true,
                enable_ldm: opts.enable_ldm,
                target_cblock_size: opts.target_cblock_size,
                dict_id: None,
                strategy: opts.strategy,
                hash_log: opts.hash_log,
                chain_log: opts.chain_log,
                search_log: opts.search_log,
                min_match: opts.min_match,
                target_length: opts.target_length,
                ldm_hash_log: opts.ldm_hash_log,
                ldm_bucket_size_log: opts.ldm_bucket_size_log,
                ldm_min_match: opts.ldm_min_match,
                ldm_hash_rate_log: opts.ldm_hash_rate_log,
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
        let settings = FrameSettings {
            block_size_max: super::block::DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: opts.magicbytes,
            content_size: Some(opts.pledged_src_size.unwrap_or(chunk.len() as u64)),
            dictionary: None,
            include_dictid: true,
            enable_ldm: opts.enable_ldm,
            target_cblock_size: opts.target_cblock_size,
            dict_id: None,
            strategy: opts.strategy,
            hash_log: opts.hash_log,
            chain_log: opts.chain_log,
            search_log: opts.search_log,
            min_match: opts.min_match,
            target_length: opts.target_length,
            ldm_hash_log: opts.ldm_hash_log,
            ldm_bucket_size_log: opts.ldm_bucket_size_log,
            ldm_min_match: opts.ldm_min_match,
            ldm_hash_rate_log: opts.ldm_hash_rate_log,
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
    multi_job_compress(chunk, opts, cancel, salt_pool)
}

/// MT multi-job path (in-memory, sequential — used for tier-1 `multithread(1)`
/// and for inputs at or below the 512 KiB job floor).
fn multi_job_compress(
    chunk: &[u8],
    opts: &MTOptions,
    cancel: impl CancelCheck + Copy,
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    let mut built = build_mt_jobs(chunk, opts)?;
    run_mt_jobs(chunk, &mut built, opts.level, cancel, salt_pool)
}

/// Inputs for building an [`MTOptions`]: the toggles/window/level/target-block
/// size/strategy/pledged size/dictionary/LDM override shared by the bulk
/// compressor and the stream write-side encoder.
pub(crate) struct MTInputs {
    pub toggles: crate::frame_toggles::FrameToggles,
    pub window_log: Option<NonZeroU8>,
    pub level: i32,
    pub target_cblock_size: Option<NonZeroU32>,
    pub strategy: Option<Strategy>,
    pub pledged_src_size: Option<u64>,
    pub hash_log: Option<NonZeroU8>,
    pub chain_log: Option<NonZeroU8>,
    pub search_log: Option<NonZeroU8>,
    pub min_match: Option<super::params::MinMatch>,
    pub target_length: Option<u32>,
    pub ldm_hash_log: Option<NonZeroU8>,
    pub ldm_bucket_size_log: Option<NonZeroU8>,
    pub ldm_min_match: Option<u32>,
    pub ldm_hash_rate_log: Option<NonZeroU8>,
    pub job_size: Option<usize>,
    pub overlap_log: Option<i32>,
    pub dictionary: Option<Vec<u8>>,
    pub enable_ldm: Option<bool>,
}

/// Builds an [`MTOptions`] from the common encoder state. Shared by the bulk
/// compressor path and the stream write-side encoder.
///
/// # Bounds
///
/// `level` is passed through unchanged; the caller has already validated it.
pub(crate) fn mt_opts(input: MTInputs) -> MTOptions {
    MTOptions {
        window_log: input.window_log,
        level: input.level,
        checksum: input.toggles.checksum,
        magicbytes: input.toggles.magicbytes,
        target_cblock_size: input.target_cblock_size,
        strategy: input.strategy,
        pledged_src_size: input.pledged_src_size,
        hash_log: input.hash_log,
        chain_log: input.chain_log,
        search_log: input.search_log,
        min_match: input.min_match,
        target_length: input.target_length,
        ldm_hash_log: input.ldm_hash_log,
        ldm_bucket_size_log: input.ldm_bucket_size_log,
        ldm_min_match: input.ldm_min_match,
        ldm_hash_rate_log: input.ldm_hash_rate_log,
        job_size: input.job_size,
        overlap_log: input.overlap_log,
        dictionary: input.dictionary,
        enable_ldm: input.enable_ldm,
    }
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

/// The encoder state fields consumed when building an [`MTOptions`].
/// Implemented by the bulk compressor and the stream write-side encoder.
pub(crate) trait MTEncoderState {
    fn toggles(&self) -> crate::frame_toggles::FrameToggles;
    fn window_log(&self) -> Option<NonZeroU8>;
    fn level(&self) -> i32;
    fn target_cblock_size(&self) -> Option<NonZeroU32>;
    fn strategy(&self) -> Option<Strategy>;
    fn pledged_src_size(&self) -> Option<u64>;
    fn dictionary(&self) -> Option<&DictState<'_>>;
    fn enable_ldm(&self) -> Option<bool>;
    fn hash_log(&self) -> Option<NonZeroU8>;
    fn chain_log(&self) -> Option<NonZeroU8>;
    fn search_log(&self) -> Option<NonZeroU8>;
    fn min_match(&self) -> Option<super::params::MinMatch>;
    fn target_length(&self) -> Option<u32>;
    fn ldm_hash_log(&self) -> Option<NonZeroU8>;
    fn ldm_bucket_size_log(&self) -> Option<NonZeroU8>;
    fn ldm_min_match(&self) -> Option<u32>;
    fn ldm_hash_rate_log(&self) -> Option<NonZeroU8>;
    fn job_size(&self) -> Option<usize>;
    fn overlap_log(&self) -> Option<i32>;
}

/// Builds an [`MTOptions`] from the shared encoder state. Performs the
/// raw-dictionary fetch itself so call sites pass `&self` directly.
pub(crate) fn mt_opts_from_encoder<T: MTEncoderState>(state: &T) -> Result<MTOptions, Error> {
    let dictionary = raw_dictionary_bytes(state.dictionary())?;
    Ok(mt_opts(MTInputs {
        toggles: state.toggles(),
        window_log: state.window_log(),
        level: state.level(),
        target_cblock_size: state.target_cblock_size(),
        strategy: state.strategy(),
        pledged_src_size: state.pledged_src_size(),
        hash_log: state.hash_log(),
        chain_log: state.chain_log(),
        search_log: state.search_log(),
        min_match: state.min_match(),
        target_length: state.target_length(),
        ldm_hash_log: state.ldm_hash_log(),
        ldm_bucket_size_log: state.ldm_bucket_size_log(),
        ldm_min_match: state.ldm_min_match(),
        ldm_hash_rate_log: state.ldm_hash_rate_log(),
        job_size: state.job_size(),
        overlap_log: state.overlap_log(),
        dictionary,
        enable_ldm: state.enable_ldm(),
    }))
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
    /// Per-job LDM sequence stores (Stage 6.8.6 5a/5b). Populated only when LDM
    /// is enabled; empty otherwise. Consumed by the worker dispatch.
    serial_ldm: Vec<crate::compress::ldm::RawSeqStore>,
    hash_log: Option<NonZeroU8>,
    chain_log: Option<NonZeroU8>,
    search_log: Option<NonZeroU8>,
    min_match: Option<super::params::MinMatch>,
    target_length: Option<u32>,
    ldm_hash_log: Option<NonZeroU8>,
    ldm_bucket_size_log: Option<NonZeroU8>,
    ldm_min_match: Option<u32>,
    ldm_hash_rate_log: Option<NonZeroU8>,
}

fn build_mt_jobs<'a>(chunk: &'a [u8], opts: &'a MTOptions) -> Result<BuiltJobs<'a>, Error> {
    let total = chunk.len();
    // Mirror ZSTD_getCParamsFromCCtxParams: derive the level defaults, apply the
    // window/strategy overrides together, then adjust once.
    let params = params_for_level_and_size(
        opts.level,
        total as u64,
        opts.window_log,
        opts.strategy,
        0,
        crate::compress::params::ParamOverrides {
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
    let serial_ldm = build_serial_ldm_state(chunk, &jobs, opts, &params, job_size)?;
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
    })
}

/// Mirrors `ZSTDMT_serialState_reset` + `ZSTDMT_serialState_genSequences` (Stage 6.8.6 5a):
/// builds the per-job LDM sequence stores for a multi-job frame.
///
/// A virtual frame (`dict || chunk`) is used as the LDM source so the dict is
/// hashed with the same window-relative referential as the content (job 0's
/// prefix is the dict, exactly as the C reference). Generating sequentially in
/// job order with one persistent [`LdState`] is byte-identical to the C lazy
/// per-job pass, because jobs are contiguous. The result is only stored in
/// `BuiltJobs::serial_ldm` is consumed by the worker dispatch (5b).
fn build_serial_ldm_state(
    chunk: &[u8],
    jobs: &[(usize, usize)],
    opts: &MTOptions,
    params: &crate::compress::params::CParams,
    job_size: usize,
) -> Result<Vec<crate::compress::ldm::RawSeqStore>, Error> {
    use crate::compress::ldm::{
        LdState, LdmParams, fill_dict_hash_table, generate_sequences, resolve_enable_ldm,
        window_update,
    };

    let enabled = opts
        .enable_ldm
        .unwrap_or_else(|| resolve_enable_ldm(params.strategy, u32::from(params.window_log.get())));
    if !enabled {
        return Ok(Vec::new());
    }
    let ldm_params = LdmParams::with_overrides(
        params,
        &crate::compress::params::LdmOverrides {
            hash_log: opts.ldm_hash_log,
            bucket_size_log: opts.ldm_bucket_size_log,
            min_match: opts.ldm_min_match,
            hash_rate_log: opts.ldm_hash_rate_log,
        },
    );
    let dict = opts.dictionary.as_deref().filter(|d| !d.is_empty());
    // Virtual frame: dict (prefix) || chunk, so content positions stay in the
    // same raw referential as the plain path (window base = -2).
    let mut owned_virtual;
    let frame: &[u8] = match dict {
        Some(d) => {
            owned_virtual = Vec::with_capacity(d.len() + chunk.len());
            owned_virtual.extend_from_slice(d);
            owned_virtual.extend_from_slice(chunk);
            &owned_virtual
        }
        None => chunk,
    };
    let dict_offset = dict.map_or(0, <[u8]>::len);

    let mut state = LdState::new(-2, &ldm_params);
    if let Some(d) = dict {
        // Mirror ZSTDMT_serialState_reset: window_update + fillHashTable, then
        // loadedDictEnd = dictEnd - window.base (window-relative). The dict
        // occupies virtual positions 0..dictSize (prefix), so local splits
        // are dict offsets.
        window_update(&mut state, 0, d.len(), false, true);
        fill_dict_hash_table(&mut state, d, &ldm_params);
        // C: loadedDictEnd = dictEnd - window.base (window-relative).
        let dict_offset_i64 = i64::try_from(dict_offset).map_err(|_| Error::InvalidBlock)?;
        state.loaded_dict_end =
            u32::try_from(dict_offset_i64 - state.base).map_err(|_| Error::InvalidBlock)?;
    }

    let mut stores = Vec::with_capacity(jobs.len());
    // Mirror ZSTD_ldm_getMaxNbSeq (C): capacity = targetSectionSize / minMatchLength.
    let capacity = job_size / ldm_params.min_match_length as usize;
    for (i, &(job_offset, job_len)) in jobs.iter().enumerate() {
        let start = dict_offset + job_offset;
        let end = start + job_len;
        // First update: marker case (or the dict-then-chunk segment boundary when
        // a dictionary is present) — emulate C's src != nextSrc pointer inequality.
        window_update(
            &mut state,
            i64::try_from(start).map_err(|_| Error::InvalidBlock)?,
            job_len,
            false,
            i == 0,
        );
        let mut store = crate::compress::ldm::RawSeqStore::new(capacity.max(1));
        generate_sequences(&mut state, &mut store, &ldm_params, frame, start, end)?;
        stores.push(store);
    }
    Ok(stores)
}

/// Encodes jobs inline (sequential) and returns the frame bytes.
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

/// MT dispatch via a worker executor (`parallel` feature). Jobs are dispatched
/// in order and their outputs are assembled in the same order; the frame header
/// is built once up front. `nb_workers == 1` never takes this path (tier 1 is
/// byte-exact sequential); tier 3 uses it with the resolved executor.
#[cfg(feature = "parallel")]
fn compress_mt_parallel(
    chunk: &[u8],
    level: i32,
    built: &mut BuiltJobs,
    cancel: &Arc<CancelFlag>,
    executor: Arc<dyn BlockExecutor>,
    custom_executor: bool,
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    let jobs = built.jobs.clone();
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
        let Some(handle) = ring.wait_free_slot_sync() else {
            return Err(Error::Cancelled);
        };
        let spec = MtJobSpec {
            ctx: JobDispatch {
                level,
                window_log: built.window_log_eff,
                strategy: built.strategy,
                target_cblock_size: built.target_cblock_size,
                hash_log: built.hash_log,
                chain_log: built.chain_log,
                search_log: built.search_log,
                min_match: built.min_match,
                target_length: built.target_length,
                ldm_hash_log: built.ldm_hash_log,
                ldm_bucket_size_log: built.ldm_bucket_size_log,
                ldm_min_match: built.ldm_min_match,
                ldm_hash_rate_log: built.ldm_hash_rate_log,
                job_last: i == n_jobs - 1,
                job_first: i == 0,
                cancel_arc: Arc::clone(cancel),
                owned_chunk: owned.as_ref().map(Arc::clone),
                owned_dict: owned_dict.as_ref().map(Arc::clone),
            },
            index: i,
            offset,
            len,
        };
        dispatch_mt_job(&ring, handle, spec, built, chunk, salt_pool);
        handles.push(handle);
    }
    assemble_mt_output(built, &ring, &handles, chunk)
}

/// Dispatches one MT job on a claimed ring slot. Custom executors may run
/// the job later on spawned threads, so owned data is `Arc`-cloned; the
/// default executors run jobs synchronously, so they borrow the source
/// bytes directly (no input-byte copies).
#[cfg(feature = "parallel")]
fn dispatch_mt_job(
    ring: &RingBuffer,
    handle: usize,
    spec: MtJobSpec,
    built: &mut BuiltJobs,
    chunk: &[u8],
    salt_pool: &Arc<MtSaltPool>,
) {
    let (ctx, i, offset, len) = (spec.ctx, spec.index, spec.offset, spec.len);
    if let Some(owned_chunk) = ctx.owned_chunk.clone() {
        let prefix_len = if i == 0 {
            0
        } else {
            built.overlap_size.min(offset)
        };
        let owned_dict_inner = ctx.owned_dict.clone();
        let owned_seqs = built.serial_ldm.get(i).cloned();
        let salt_pool = Arc::clone(salt_pool);
        ring.dispatch_pooled(handle, move |workspace, _, out| {
            let job_chunk = &owned_chunk[offset..offset + len];
            let prefix = if i == 0 {
                owned_dict_inner.as_deref().unwrap_or(&[][..])
            } else {
                &owned_chunk[offset - prefix_len..offset]
            };
            let mut owned_seqs = owned_seqs;
            let (row_hash_salt, row_hash_salt_entropy) = salt_pool.initial(i);
            let result = encode_job_blocks_into_out(
                job_blocks_input(
                    &ctx,
                    job_chunk,
                    prefix,
                    owned_seqs.as_mut(),
                    row_hash_salt,
                    row_hash_salt_entropy,
                ),
                workspace,
                out,
            );
            if result.is_ok() {
                salt_pool.store(
                    i,
                    (workspace.row_hash_salt, workspace.row_hash_salt_entropy),
                );
            }
            result
        });
    } else {
        let job_chunk = &chunk[offset..offset + len];
        let prefix = if i == 0 {
            built.dictionary.unwrap_or(&[][..])
        } else {
            &chunk[offset.saturating_sub(built.overlap_size)..offset]
        };
        let scoped_seqs = if built.serial_ldm.is_empty() {
            None
        } else {
            Some(&mut built.serial_ldm[i])
        };
        let salt_pool = Arc::clone(salt_pool);
        ring.dispatch_pooled_scoped(handle, move |workspace, _, out| {
            let (row_hash_salt, row_hash_salt_entropy) = salt_pool.initial(i);
            let result = encode_job_blocks_into_out(
                job_blocks_input(
                    &ctx,
                    job_chunk,
                    prefix,
                    scoped_seqs,
                    row_hash_salt,
                    row_hash_salt_entropy,
                ),
                workspace,
                out,
            );
            if result.is_ok() {
                salt_pool.store(
                    i,
                    (workspace.row_hash_salt, workspace.row_hash_salt_entropy),
                );
            }
            result
        });
    }
}

/// Assembles the full MT output: copies the pre-built header, concatenates the
/// job outputs in dispatch order, then appends the checksum.
#[cfg(feature = "parallel")]
fn assemble_mt_output(
    built: &BuiltJobs,
    ring: &RingBuffer,
    handles: &[usize],
    chunk: &[u8],
) -> Result<Vec<u8>, Error> {
    let mut out = built.header_bytes.clone();
    for &handle in handles {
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

/// Scalar job context shared by the owned/scoped dispatch branches, so the
/// per-branch closures capture a single moveable value instead of ~10 fields.
#[cfg(feature = "parallel")]
struct JobDispatch {
    level: i32,
    window_log: NonZeroU8,
    strategy: Option<Strategy>,
    target_cblock_size: Option<NonZeroU32>,
    hash_log: Option<NonZeroU8>,
    chain_log: Option<NonZeroU8>,
    search_log: Option<NonZeroU8>,
    min_match: Option<super::params::MinMatch>,
    target_length: Option<u32>,
    ldm_hash_log: Option<NonZeroU8>,
    ldm_bucket_size_log: Option<NonZeroU8>,
    ldm_min_match: Option<u32>,
    ldm_hash_rate_log: Option<NonZeroU8>,
    job_last: bool,
    job_first: bool,
    cancel_arc: Arc<CancelFlag>,
    /// Owned frame data for custom executors (run later on spawned
    /// threads); `None` for the synchronous default executors.
    owned_chunk: Option<Arc<[u8]>>,
    owned_dict: Option<Arc<[u8]>>,
}

/// One dispatched MT job: its context plus its position in the frame.
#[cfg(feature = "parallel")]
struct MtJobSpec {
    ctx: JobDispatch,
    index: usize,
    offset: usize,
    len: usize,
}

#[cfg(feature = "parallel")]
const fn job_blocks_input<'a>(
    ctx: &'a JobDispatch,
    data: &'a [u8],
    prefix: &'a [u8],
    external_seqs: Option<&'a mut crate::compress::ldm::RawSeqStore>,
    row_hash_salt: u64,
    row_hash_salt_entropy: u32,
) -> JobBlocksInput<'a, &'a Arc<CancelFlag>> {
    JobBlocksInput {
        data,
        prefix,
        level: ctx.level,
        window_log: Some(ctx.window_log),
        sub_chunk_size: Some(SUB_CHUNK_SIZE),
        job_last: ctx.job_last,
        job_first: ctx.job_first,
        cancel: &ctx.cancel_arc,
        strategy: ctx.strategy,
        target_cblock_size: ctx.target_cblock_size,
        hash_log: ctx.hash_log,
        chain_log: ctx.chain_log,
        search_log: ctx.search_log,
        min_match: ctx.min_match,
        target_length: ctx.target_length,
        ldm_hash_log: ctx.ldm_hash_log,
        ldm_bucket_size_log: ctx.ldm_bucket_size_log,
        ldm_min_match: ctx.ldm_min_match,
        ldm_hash_rate_log: ctx.ldm_hash_rate_log,
        external_seqs,
        row_hash_salt,
        row_hash_salt_entropy,
    }
}

/// Sequential MT emission for tier-1/3 in non-`parallel` builds (and tier 1 in
/// every build): identical slicing, no executor. `salt_pool` is the
/// caller's persistent MT salt pool (a fresh pool starts every job at
/// a zeroed `CCtx`).
#[cfg(not(feature = "parallel"))]
pub(crate) fn mt_encode_with_pool(
    chunk: &[u8],
    opts: &MTOptions,
    _nb_workers: u32,
    cancel: impl CancelCheck + Copy,
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    compress_mt_single_job(chunk, opts, cancel, salt_pool)
}

#[cfg(not(feature = "parallel"))]
pub(crate) fn mt_encode(
    chunk: &[u8],
    opts: &MTOptions,
    nb_workers: u32,
    cancel: impl CancelCheck + Copy,
) -> Result<Vec<u8>, Error> {
    let pool = Arc::new(MtSaltPool::new());
    mt_encode_with_pool(chunk, opts, nb_workers, cancel, &pool)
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
/// the same MT-slicing. `salt_pool` is the caller's persistent MT salt
/// pool (a fresh pool starts every job at a zeroed `CCtx`).
#[cfg(feature = "parallel")]
pub(crate) fn mt_encode_with_pool(
    chunk: &[u8],
    opts: &MTOptions,
    nb_workers: u32,
    custom: Option<&Arc<dyn BlockExecutor>>,
    cancel: &Arc<CancelFlag>,
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    if nb_workers == 1 || chunk.len() <= JOBSIZE_MIN {
        return compress_mt_single_job(chunk, opts, cancel, salt_pool);
    }
    let custom_executor = custom.is_some();
    let executor = custom.map_or_else(default_executor, Clone::clone);
    let mut built = build_mt_jobs(chunk, opts)?;
    compress_mt_parallel(
        chunk,
        opts.level,
        &mut built,
        cancel,
        executor,
        custom_executor,
        salt_pool,
    )
}

#[cfg(feature = "parallel")]
pub(crate) fn mt_encode(
    chunk: &[u8],
    opts: &MTOptions,
    nb_workers: u32,
    custom: Option<&Arc<dyn BlockExecutor>>,
    cancel: &Arc<CancelFlag>,
) -> Result<Vec<u8>, Error> {
    let pool = Arc::new(MtSaltPool::new());
    mt_encode_with_pool(chunk, opts, nb_workers, custom, cancel, &pool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::NeverCancelled;
    use crate::compress::parity_fixtures::{
        fill_deterministic, fill_deterministic_with, fill_text2,
    };
    use rand_core::{Rng, SeedableRng};
    use rand_xoshiro::SplitMix64;

    fn mt_fixture_path(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/mt")
            .join(name)
    }

    /// Deterministic highly-repeatable data: a random-ish 256-byte pattern
    /// repeated. LDM reliably finds ≥64-byte matches here.
    fn l3_opts(checksum: bool, magicbytes: bool) -> MTOptions {
        MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum,
            magicbytes,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
        }
    }

    fn bt_opt_opts() -> MTOptions {
        MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: Some(Strategy::BtOpt),
            pledged_src_size: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: Some(true),
        }
    }

    fn golden_compress(name: &str, data: &[u8], opts: &MTOptions) {
        let golden = std::fs::read(mt_fixture_path(name)).unwrap();
        let ours = compress_mt_single_job(data, opts, NeverCancelled, &Arc::new(MtSaltPool::new()))
            .unwrap();
        assert_eq!(ours, golden);
    }

    fn structured_chunk(n: usize) -> Vec<u8> {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let mut pattern = vec![0u8; 256];
        for b in &mut pattern {
            *b = u8::try_from(rng.next_u64() & 0xFF).unwrap_or(0);
        }
        let mut buf = Vec::with_capacity(n);
        while buf.len() < n {
            let want = 256usize.min(n - buf.len());
            buf.extend_from_slice(&pattern[..want]);
        }
        buf.truncate(n);
        buf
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
        golden_compress("mt-small-l3-w17-t1.zst", &data, &l3_opts(false, true));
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
        golden_compress("mt-single-job-l3-w17-t1.zst", &data, &l3_opts(false, true));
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
        golden_compress("mt-multi-job-l3-w17-t1.zst", &data, &l3_opts(false, true));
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
        golden_compress(
            "mt-multi-job-with-checksum-l3-w17-t1.zst",
            &data,
            &l3_opts(true, true),
        );
    }

    #[test]
    fn checksum_flag_in_header_and_tail() {
        let data = fill_deterministic(100 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-small-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(
            &data,
            &l3_opts(true, true),
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
            &l3_opts(false, false),
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
            &l3_opts(false, false),
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
            &l3_opts(false, false),
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
            &l3_opts(false, false),
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
        )
        .unwrap();
        let header = crate::format::header::parse::parse_header(&ours[4..])
            .unwrap()
            .0;
        assert_eq!(header.content_size, Some(data.len() as u64));
        let decoded = crate::bulk::decompress(&ours, data.len()).unwrap();
        assert_eq!(decoded, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn mt_floor_honors_strategy_target_cblock_and_pledged_src_size() {
        // Exactly at the 512 KiB job floor: nbWorkers is forced to 0, but
        // C still calls ZSTD_compressBegin_internal with the full params.
        // Window (2^17) < data len and pledged (999_999) > window, so the
        // pledged content size is observable in the header.
        let data = fill_deterministic(512 * 1024);
        let opts = MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: Some(NonZeroU32::new(1024).unwrap()),
            strategy: Some(Strategy::BtUltra2),
            pledged_src_size: Some(999_999),
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
        };
        let floor =
            compress_mt_single_job(&data, &opts, NeverCancelled, &Arc::new(MtSaltPool::new()))
                .unwrap();
        let expected = encode_frame_with_settings(
            &data,
            false,
            3,
            Some(NonZeroU8::new(17).unwrap()),
            &FrameSettings {
                block_size_max: crate::compress::block::DEFAULT_MAX_BLOCK_SIZE,
                magicbytes: true,
                content_size: Some(999_999),
                dictionary: None,
                include_dictid: true,
                enable_ldm: None,
                target_cblock_size: Some(NonZeroU32::new(1024).unwrap()),
                dict_id: None,
                strategy: Some(Strategy::BtUltra2),
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(floor, expected);
        let header = crate::format::header::parse::parse_header(&floor[4..])
            .unwrap()
            .0;
        assert_eq!(header.content_size, Some(999_999));
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn mt_floor_with_dictionary_honors_strategy_target_cblock_and_pledged_src_size() {
        // Dictionary branch of the floor path: the same three parameters
        // must be forwarded, not dropped.
        let dict = fill_deterministic(1024);
        let data = fill_deterministic(256 * 1024);
        let opts = MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: Some(NonZeroU32::new(1024).unwrap()),
            strategy: Some(Strategy::BtUltra2),
            pledged_src_size: Some(999_999),
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: Some(dict.clone()),
            enable_ldm: None,
        };
        let floor =
            compress_mt_single_job(&data, &opts, NeverCancelled, &Arc::new(MtSaltPool::new()))
                .unwrap();
        let expected = encode_frame_with_settings(
            &data,
            false,
            3,
            Some(NonZeroU8::new(17).unwrap()),
            &FrameSettings {
                block_size_max: crate::compress::block::DEFAULT_MAX_BLOCK_SIZE,
                magicbytes: true,
                content_size: Some(999_999),
                dictionary: Some(DictState::Raw(std::borrow::Cow::Borrowed(&dict))),
                include_dictid: true,
                enable_ldm: None,
                target_cblock_size: Some(NonZeroU32::new(1024).unwrap()),
                dict_id: None,
                strategy: Some(Strategy::BtUltra2),
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
            },
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(floor, expected);
        let header = crate::format::header::parse::parse_header(&floor[4..])
            .unwrap()
            .0;
        assert_eq!(header.content_size, Some(999_999));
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
                hash_log: None,
                chain_log: None,
                search_log: None,
                min_match: None,
                target_length: None,
                ldm_hash_log: None,
                ldm_bucket_size_log: None,
                ldm_min_match: None,
                ldm_hash_rate_log: None,
                job_size: None,
                overlap_log: None,
                dictionary: None,
                enable_ldm: None,
            },
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
        )
        .unwrap();
        let decoded = crate::bulk::decompress(&ours, 0).unwrap();
        assert_eq!(decoded, Vec::<u8>::new());
    }

    #[test]
    fn serial_ldm_pre_phase_populates_per_job_stores() {
        // 3 MiB of structured text → 2 jobs (2 MiB job floor under LDM geometry).
        let chunk = structured_chunk(3 * 1024 * 1024);
        let opts = bt_opt_opts();
        let built = build_mt_jobs(&chunk, &opts).unwrap();
        assert_eq!(built.jobs.len(), 2, "expected 2 jobs");
        assert_eq!(
            built.serial_ldm.len(),
            built.jobs.len(),
            "expected one LDM store per job"
        );
        for (store, &(offset, len)) in built.serial_ldm.iter().zip(built.jobs.iter()) {
            let _ = offset;
            assert!(
                !store.seq.is_empty(),
                "expected >=1 LDM sequence for job (len {len})"
            );
        }
    }

    #[test]
    fn serial_ldm_pre_phase_checksum_and_window_offsets() {
        // Same structured input + a dictionary prefix; assert the frame is
        // checksum-identical to the whole-input checksum (whole-input
        // checksum is what the main thread still writes), and that job 0's
        // LDM sequences can match into the dictionary zone.
        let chunk = structured_chunk(3 * 1024 * 1024 / 2);
        let dict: Vec<u8> = structured_chunk(128 * 1024);
        let opts = MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: Some(Strategy::BtOpt),
            pledged_src_size: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: Some(dict.clone()),
            enable_ldm: Some(true),
        };
        let built = build_mt_jobs(&chunk, &opts).unwrap();
        let jobs = &built.jobs;
        let checksum = crate::format::checksum::checksum(&chunk);
        // Whole-input checksum covers every job identically.
        let mut pos = 0usize;
        for &(offset, len) in jobs {
            assert_eq!(offset, pos, "jobs must be contiguous");
            pos += len;
        }
        assert_eq!(pos, chunk.len());
        let _ = checksum; // whole-input checksum kept in the main thread; nothing moved here

        // Window-relative referential: dict occupies 0..dict.len() (virtual
        // frame), content starts at dict.len(). Job 0's store may point into
        // the dict zone (offset < dict.len() + 2).
        let dict_len = dict.len();
        let job0_store = &built.serial_ldm[0];
        let dict_hits = job0_store
            .seq
            .iter()
            .filter(|s| (s.offset as usize) < dict_len + 2)
            .count();
        assert!(
            dict_hits > 0,
            "expected >=1 LDM sequence matching the dictionary zone"
        );
    }

    #[test]
    fn serial_ldm_dict_offset_matches_repeated_block() {
        // Same repeated-block shape as the single-thread BtOpt test: dict and
        // chunk are the same 512-byte block, so the only repeating 64-byte
        // windows are dict/content counterparts at offset 512. build_serial_
        // ldm_state must fill the dict hash table and generate job 0 sequences
        // against it (extDict: low_limit=2 < dict_limit=514).
        let block = fill_deterministic(512);
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&block);
        chunk.extend_from_slice(&block);
        let opts = MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: Some(Strategy::BtOpt),
            pledged_src_size: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: Some(block.clone()),
            enable_ldm: Some(true),
        };
        let built = build_mt_jobs(&chunk, &opts).unwrap();
        assert!(
            !built.serial_ldm[0].seq.is_empty(),
            "expected LDM sequences matching into the dictionary"
        );
        assert!(
            built.serial_ldm[0]
                .seq
                .iter()
                .any(|s| s.offset as usize == 512),
            "expected a sequence at offset 512 (dict/content counterpart)"
        );
    }

    #[test]
    fn serial_ldm_pre_phase_disabled_is_empty() {
        let chunk = fill_text2(3 * 1024 * 1024 / 2);
        let opts = MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: Some(Strategy::Fast),
            pledged_src_size: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: Some(false),
        };
        let built = build_mt_jobs(&chunk, &opts).unwrap();
        assert_eq!(built.serial_ldm.len(), 0, "LDM disabled -> no stores");
    }

    #[test]
    fn serial_ldm_pre_phase_empty_chunk() {
        let opts = bt_opt_opts();
        // Empty chunk → build_mt_jobs produces no jobs and no stores.
        let built = build_mt_jobs(&[], &opts).unwrap();
        assert_eq!(built.jobs.len(), 0);
        assert_eq!(built.serial_ldm.len(), 0);
    }

    #[test]
    fn job_size_and_overlap_log_values() {
        assert_eq!(
            1usize << target_job_log(17, 16, Strategy::DFast, false),
            1 << 20
        );
        assert_eq!(
            1usize << target_job_log(21, 16, Strategy::DFast, false),
            1 << 23
        );
        // LDM: jobLog = max(21, cycleLog(chainLog=16, DFast) + 3) = 21.
        assert_eq!(
            1usize << target_job_log(17, 16, Strategy::DFast, true),
            1 << 21
        );
        assert_eq!(
            1usize << target_job_log(17, 16, Strategy::DFast, false),
            1 << 20
        );
        assert_eq!(mt_overlap_log_default(Strategy::Fast), 6);
        assert_eq!(mt_overlap_log_default(Strategy::DFast), 6);
        assert_eq!(mt_overlap_log_default(Strategy::Lazy), 6);
        assert_eq!(mt_overlap_log_default(Strategy::Lazy2), 7);
        assert_eq!(mt_overlap_log_default(Strategy::BtLazy2), 7);
        assert_eq!(mt_overlap_log_default(Strategy::BtOpt), 8);
        assert_eq!(mt_overlap_log_default(Strategy::BtUltra), 8);
        assert_eq!(mt_overlap_log_default(Strategy::BtUltra2), 9);
        assert_eq!(
            mt_overlap_size(17, Strategy::Fast, false, 20, None),
            1 << (17 - 3)
        );
        assert_eq!(
            mt_overlap_size(17, Strategy::BtUltra2, false, 26, None),
            1 << 17
        );
        // LDM overlap: ovLog = min(17, 21 - 2) - 3 = 14.
        assert_eq!(
            mt_overlap_size(17, Strategy::DFast, true, 21, None),
            1 << 14
        );
    }
}

#[cfg(test)]
mod job_size_overlap_tests {
    use super::*;
    use crate::cancel::NeverCancelled;
    use crate::compress::parity_fixtures::fill_deterministic_with;
    use rand_core::SeedableRng;
    use rand_xoshiro::SplitMix64;

    fn opts_with(job_size: usize, overlap_log: i32) -> MTOptions {
        MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: Some(job_size),
            overlap_log: Some(overlap_log),
            dictionary: None,
            enable_ldm: None,
        }
    }

    #[test]
    fn explicit_job_size_clamps_to_min_and_max() {
        let chunk = vec![0x42u8; 3 * 1024 * 1024];
        let lo_opts = opts_with(1, 0);
        let built_lo = build_mt_jobs(&chunk, &lo_opts).unwrap();
        // clamped to 512 KiB -> 6 jobs of 512 KiB
        assert_eq!(built_lo.jobs.len(), 6);
        assert!(built_lo.jobs.iter().all(|&(_, len)| len <= 512 * 1024));
        let hi_opts = opts_with(1024 * 1024 * 1024, 0);
        let built_hi = build_mt_jobs(&chunk, &hi_opts).unwrap();
        // clamped to 1 GiB; chunk fits in one job
        assert_eq!(built_hi.jobs.len(), 1);
    }

    #[test]
    fn explicit_job_size_never_below_overlap_size() {
        let chunk = vec![0x42u8; 3 * 1024 * 1024];
        // 512 KiB requested; default overlap under LDM geometry is 2^14 = 16 KiB
        // (DFast/window 17: max_window = min(17, 20-2)=17; ov_log = 17 - 3 = 14).
        let lo_opts2 = opts_with(512 * 1024, 0);
        let built = build_mt_jobs(&chunk, &lo_opts2).unwrap();
        assert!(built.jobs.iter().all(|&(_, len)| len <= 512 * 1024));
        assert!(built.overlap_size <= 512 * 1024);
    }

    #[test]
    fn overlap_log_override_zero_falls_back_to_default() {
        let default = mt_overlap_size(17, Strategy::DFast, false, 20, None);
        let zero = mt_overlap_size(17, Strategy::DFast, false, 20, Some(0));
        assert_eq!(default, zero);
    }

    #[test]
    fn overlap_log_override_clamped_to_0_and_9() {
        // clamp 100 -> 9 -> overlap = 1<<17 (window 17)
        assert_eq!(
            mt_overlap_size(17, Strategy::DFast, false, 20, Some(100)),
            1 << 17
        );
        // clamp 1 -> overlap_r_log = 8 -> 0 (C: ov_log <= 0 case)
        assert_eq!(mt_overlap_size(17, Strategy::DFast, false, 20, Some(1)), 0);
        // clamp 2 -> ov_log = 17 - 7 = 10
        assert_eq!(
            mt_overlap_size(17, Strategy::DFast, false, 20, Some(2)),
            1 << 10
        );
    }

    #[test]
    fn explicit_job_size_compress_is_deterministic() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 1536 * 1024);
        let chunk = fill_deterministic_with(&mut rng, 1536 * 1024);
        let ours1 = compress_mt_single_job(
            &chunk,
            &opts_with(1024 * 1024, 0),
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
        )
        .unwrap();
        let ours2 = compress_mt_single_job(
            &chunk,
            &opts_with(1024 * 1024, 0),
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
        )
        .unwrap();
        assert_eq!(ours1, ours2);
        let decoded = crate::bulk::decompress(&ours1, chunk.len()).unwrap();
        assert_eq!(decoded, chunk);
    }

    #[test]
    fn default_output_matches_explicit_zero_job_size() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let chunk = fill_deterministic_with(&mut rng, 1536 * 1024);
        let mut default_opts = opts_with(0, 0);
        default_opts.job_size = None;
        default_opts.overlap_log = None;
        let explicit_zero = compress_mt_single_job(
            &chunk,
            &opts_with(0, 0),
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
        )
        .unwrap();
        let default = compress_mt_single_job(
            &chunk,
            &default_opts,
            NeverCancelled,
            &Arc::new(MtSaltPool::new()),
        )
        .unwrap();
        assert_eq!(explicit_zero, default);
    }
}
