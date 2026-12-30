use std::num::{NonZeroU8, NonZeroU32};
use std::sync::Arc;

use crate::cancel::CancelCheck;
use crate::compress::DEFAULT_MAX_BLOCK_SIZE;
use crate::compress::frame::{FrameSettings, encode_frame_with_settings_with_workspace};
use crate::compress::params::{MinMatch, cycle_log};
use crate::dict::DictState;
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::CompressWorkspace;

use super::encode::MtSaltPool;
use super::jobs::multi_job_compress;

/// C reference `ZSTDMT_JOBSIZE_MIN`: explicit-size floor for jobSize.
pub(super) const JOBSIZE_MIN: usize = 512 * 1024;

/// C reference `ZSTDMT_JOBSIZE_MAX`: 256 MiB on 32-bit, 1 GiB on 64-bit.
pub(super) const JOBSIZE_MAX: usize = if cfg!(target_pointer_width = "64") {
    1024 * 1024 * 1024
} else {
    256 * 1024 * 1024
};

/// C reference `ZSTDMT_JOBLOG_MAX`: 1 GiB on 64-bit, 256 MiB on 32-bit.
pub(super) const JOBLOG_MAX: u32 = if cfg!(target_pointer_width = "64") {
    30
} else {
    28
};

/// C reference `ZSTDMT_computeTargetJobLog`. LDM: `MAX(21, cycleLog(chainLog, strategy) + 3)`;
/// non-LDM: `MAX(20, windowLog + 2)`. Capped by `ZSTDMT_JOBLOG_MAX`.
pub(super) fn target_job_log(
    window_log: i32,
    chain_log: u8,
    strategy: Strategy,
    ldm_enabled: bool,
) -> u32 {
    let log = if ldm_enabled {
        (cycle_log(chain_log, strategy) + 3).max(21)
    } else {
        window_log.saturating_add(2).max(20).cast_unsigned()
    };
    log.min(JOBLOG_MAX)
}

/// C reference `ZSTDMT_overlapLog_default` (strategy-dependent, no explicit override).
pub(super) const fn mt_overlap_log_default(strategy: Strategy) -> i32 {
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

/// How `-T0` auto-threading counts cores: `physical` (C
/// `UTIL_countPhysicalCores`, default) or `logical`
/// (`UTIL_countLogicalCores`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerCountMode {
    /// Physical cores (`/proc/cpuinfo` siblings / cpu cores ratio on Linux).
    Physical,
    /// Logical cores (`available_parallelism`).
    Logical,
}

fn logical_core_count() -> NonZeroU32 {
    std::thread::available_parallelism().map_or(NonZeroU32::MIN, |n| {
        NonZeroU32::new(u32::try_from(n.get()).unwrap_or(u32::MAX)).unwrap_or(NonZeroU32::MIN)
    })
}

/// Parses `siblings` / `cpu cores` from `/proc/cpuinfo` text (C
/// `UTIL_countCores` Linux path): physical = logical / (siblings / cpu cores)
/// when the ratio exceeds 1. Returns `None` when either field is missing or
/// unparsable.
pub(crate) fn parse_physical_cores(text: &str, logical: NonZeroU32) -> Option<NonZeroU32> {
    let mut siblings: Option<u32> = None;
    let mut cpu_cores: Option<u32> = None;
    for line in text.lines() {
        let value = if line.starts_with("siblings") {
            &mut siblings
        } else if line.starts_with("cpu cores") {
            &mut cpu_cores
        } else {
            continue;
        };
        let sep = line.find(':')?;
        let parsed = line[sep + 1..].trim().parse::<u32>().ok()?;
        *value = Some(parsed);
    }
    let (siblings, cpu_cores) = (siblings?, cpu_cores?);
    if siblings > cpu_cores && siblings > 0 && cpu_cores > 0 {
        let ratio = siblings / cpu_cores;
        if ratio > 1 && logical.get() > ratio {
            return Some(NonZeroU32::new(logical.get() / ratio).unwrap_or(NonZeroU32::MIN));
        }
    }
    Some(logical)
}

/// Physical core count on Linux from `/proc/cpuinfo` (C `UTIL_countCores`
/// physical path). `None` on non-Linux or when the file is unavailable /
/// unparsable; callers fall back to `available_parallelism()`.
#[cfg(target_os = "linux")]
pub(crate) fn physical_core_count() -> Option<NonZeroU32> {
    let text = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    parse_physical_cores(&text, logical_core_count())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn physical_core_count() -> Option<NonZeroU32> {
    None
}

/// Resolves the `-T0` default to a non-zero worker count: physical cores for
/// [`WorkerCountMode::Physical`] (falling back to `available_parallelism()`
/// when physical detection fails), logical cores for
/// [`WorkerCountMode::Logical`].
pub(crate) fn resolve_worker_count(mode: WorkerCountMode) -> NonZeroU32 {
    match mode {
        WorkerCountMode::Physical => physical_core_count().unwrap_or_else(logical_core_count),
        WorkerCountMode::Logical => logical_core_count(),
    }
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
    pub(crate) min_match: Option<MinMatch>,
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
    /// `maxBlockSize` (`0` = default `DEFAULT_MAX_BLOCK_SIZE`, C
    /// `ZSTD_resolveMaxBlockSize`). Stored as `u32` like the encoder
    /// states that feed it, not `Option` like `job_size`: `0` is the
    /// documented default, and jobs resolve it once in `BuiltJobs`.
    pub(crate) max_block_size: u32,
}
impl MTOptions {
    pub(crate) const fn overrides(&self) -> crate::compress::params::ParamOverrides {
        let Self {
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
            ..
        } = self;
        crate::compress::params::ParamOverrides {
            hash_log: *hash_log,
            chain_log: *chain_log,
            search_log: *search_log,
            min_match: *min_match,
            target_length: *target_length,
            ldm_hash_log: *ldm_hash_log,
            ldm_bucket_size_log: *ldm_bucket_size_log,
            ldm_min_match: *ldm_min_match,
            ldm_hash_rate_log: *ldm_hash_rate_log,
        }
    }
}

/// job floor (`<= JOBSIZE_MIN`) this delegates verbatim to the plain single-thread
/// path (as in the C reference: nbWorkers is set to 0 and MT never engages).
///
/// # Errors
///
/// Returns the underlying encoder error.
#[cfg(test)]
pub(crate) fn compress_mt_single_job(
    chunk: &[u8],
    opts: &MTOptions,
    cancel: impl CancelCheck + Copy,
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    let mut workspace = CompressWorkspace::new();
    compress_mt_single_job_with_workspace(chunk, opts, cancel, salt_pool, &mut workspace)
}

/// The `<= JOBSIZE_MIN` single-thread delegation, reusing `workspace`
/// instead of a fresh one. C sets `nbWorkers` to 0 there and runs the
/// plain path on the main `CCtx`, so the persisted row hash-salt state
/// must advance across calls on the same `Compressor`; larger inputs
/// keep the multi-job `salt_pool` path.
pub(crate) fn compress_mt_single_job_with_workspace(
    chunk: &[u8],
    opts: &MTOptions,
    cancel: impl CancelCheck + Copy,
    salt_pool: &Arc<MtSaltPool>,
    workspace: &mut CompressWorkspace,
) -> Result<Vec<u8>, Error> {
    if chunk.len() <= JOBSIZE_MIN {
        let block_size_max = if opts.max_block_size == 0 {
            DEFAULT_MAX_BLOCK_SIZE
        } else {
            opts.max_block_size as usize
        };
        if let Some(dict) = opts.dictionary.as_deref() {
            let dictionary =
                (!dict.is_empty()).then_some(DictState::Raw(std::borrow::Cow::Borrowed(dict)));
            let settings = FrameSettings {
                block_size_max,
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
            return encode_frame_with_settings_with_workspace(
                chunk,
                opts.checksum,
                opts.level,
                opts.window_log,
                &settings,
                workspace,
                cancel,
            );
        }
        let settings = FrameSettings {
            block_size_max,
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
        return encode_frame_with_settings_with_workspace(
            chunk,
            opts.checksum,
            opts.level,
            opts.window_log,
            &settings,
            workspace,
            cancel,
        );
    }
    multi_job_compress(chunk, opts, cancel, salt_pool)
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
    pub min_match: Option<MinMatch>,
    pub target_length: Option<u32>,
    pub ldm_hash_log: Option<NonZeroU8>,
    pub ldm_bucket_size_log: Option<NonZeroU8>,
    pub ldm_min_match: Option<u32>,
    pub ldm_hash_rate_log: Option<NonZeroU8>,
    pub job_size: Option<usize>,
    pub overlap_log: Option<i32>,
    pub dictionary: Option<Vec<u8>>,
    pub enable_ldm: Option<bool>,
    pub max_block_size: u32,
}

impl Default for MTInputs {
    /// Defaults matching the former test builder `mt_options`: magic bytes
    /// on, checksum off (via [`crate::frame_toggles::FrameToggles::default`]),
    /// every override `None` and `max_block_size` 0. Test call sites
    /// override the fields they care about with `..MTInputs::default()`.
    fn default() -> Self {
        Self {
            toggles: crate::frame_toggles::FrameToggles::default(),
            window_log: None,
            level: 0,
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
            max_block_size: 0,
        }
    }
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
        max_block_size: input.max_block_size,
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
    fn min_match(&self) -> Option<MinMatch>;
    fn target_length(&self) -> Option<u32>;
    fn ldm_hash_log(&self) -> Option<NonZeroU8>;
    fn ldm_bucket_size_log(&self) -> Option<NonZeroU8>;
    fn ldm_min_match(&self) -> Option<u32>;
    fn ldm_hash_rate_log(&self) -> Option<NonZeroU8>;
    fn job_size(&self) -> Option<usize>;
    fn overlap_log(&self) -> Option<i32>;
    fn max_block_size(&self) -> u32;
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
        max_block_size: state.max_block_size(),
    }))
}

/// Test builder for [`MTOptions`]: delegates to [`mt_opts`]. Call sites
/// construct an [`MTInputs`] and override only the fields they care about
/// with `..MTInputs::default()`. Not `const`: a `const fn` taking
/// `MTInputs` by value fails with E0493 (the `Vec` dictionary's
/// destructor cannot be evaluated at compile time).
#[cfg(test)]
pub(crate) fn mt_options(input: MTInputs) -> MTOptions {
    mt_opts(input)
}
