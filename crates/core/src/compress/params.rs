//! Compression parameters, faithful port of the C reference
//! `ZSTD_getCParams` (`clevels.h` table + `ZSTD_getCParams_internal` +
//! `ZSTD_adjustCParams_internal` + `ZSTD_clampCParams`).

use crate::DEFAULT_COMPRESSION_LEVEL;
use crate::common::highbit32;
use crate::compress::params::MinMatch::{MinMatch3, MinMatch4, MinMatch5, MinMatch6, MinMatch7};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::parameters::validate_level;
use std::num::NonZeroU8;

/// Wraps a u8 that is guaranteed nonzero; falls back to 1 only for the
/// value-1 case that cannot occur in valid C parameters.
/// Note: this helper is used in const contexts where the argument is known
/// non-zero by construction (`CLEVEL_TABLE` and callers after clamping).
pub(crate) const fn nz(v: u8) -> NonZeroU8 {
    match NonZeroU8::new(v) {
        Some(x) => x,
        None => NonZeroU8::MIN,
    }
}

/// Converts a u32 that is known to fit in u8 (bounds are clamped before
/// use) to `NonZeroU8`; falls back to 1 for the impossible out-of-range case
/// so non-const clamp paths stay total.
fn nz_u32(v: u32) -> NonZeroU8 {
    u8::try_from(v)
        .ok()
        .and_then(NonZeroU8::new)
        .unwrap_or(NonZeroU8::MIN)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Ord, PartialOrd)]
/// Minimum-match values (3..=8).
pub enum MinMatch {
    /// Minimum match length 3.
    MinMatch3 = 3,
    /// Minimum match length 4.
    MinMatch4,
    /// Minimum match length 5.
    MinMatch5,
    /// Minimum match length 6.
    MinMatch6,
    /// Minimum match length 7.
    MinMatch7,
    /// Minimum match length 8.
    MinMatch8,
}

impl MinMatch {
    /// Maps a validated min-match value (3..=7) to the enum variant.
    pub(crate) const fn from_u8(v: u8) -> Option<Self> {
        match v {
            3 => Some(Self::MinMatch3),
            4 => Some(Self::MinMatch4),
            5 => Some(Self::MinMatch5),
            6 => Some(Self::MinMatch6),
            7 => Some(Self::MinMatch7),
            _ => None,
        }
    }
}

/// Overrides applied on top of the level/size table row (C's
/// `ZSTD_cParams` overrides for the effective parameters).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParamOverrides {
    /// Hash log override.
    pub hash_log: Option<NonZeroU8>,
    /// Chain log override.
    pub chain_log: Option<NonZeroU8>,
    /// Search log override.
    pub search_log: Option<NonZeroU8>,
    /// Minimum-match override.
    pub min_match: Option<MinMatch>,
    /// Target length override.
    pub target_length: Option<u32>,
    /// LDM hash log override.
    pub ldm_hash_log: Option<NonZeroU8>,
    /// LDM bucket-size log override.
    pub ldm_bucket_size_log: Option<NonZeroU8>,
    /// LDM minimum-match override.
    pub ldm_min_match: Option<u32>,
    /// LDM hash-rate log override.
    pub ldm_hash_rate_log: Option<NonZeroU8>,
}

/// Mirrors the C reference `ZSTD_compressionParameters`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CParams {
    /// Window log.
    pub window_log: NonZeroU8,
    /// Chain log.
    pub chain_log: NonZeroU8,
    /// Hash log.
    pub hash_log: NonZeroU8,
    /// Search log.
    pub search_log: NonZeroU8,
    /// Minimum match.
    pub min_match: MinMatch,
    /// Target length.
    pub target_length: u32,
    /// Compression strategy.
    pub strategy: Strategy,
}

impl CParams {
    pub(crate) const fn new(
        window_log: u8,
        chain_log: u8,
        hash_log: u8,
        search_log: u8,
        min_match: MinMatch,
        target_length: u32,
        strategy: Strategy,
    ) -> Self {
        Self {
            window_log: nz(window_log),
            chain_log: nz(chain_log),
            hash_log: nz(hash_log),
            search_log: nz(search_log),
            min_match,
            target_length,
            strategy,
        }
    }
}

/// Pre-defined compression level parameters (`ZSTD_defaultCParameters`,
/// `clevels.h`), merging the level table with the strategy table. Each row is
/// a `CParams` with the row's strategy.
const CLEVEL_TABLE: [[CParams; 23]; 4] = [
    [
        // srcSize > 256 KB ("default")
        CParams::new(19, 12, 13, 1, MinMatch6, 1, Strategy::Fast), // base for negative levels
        CParams::new(19, 13, 14, 1, MinMatch7, 0, Strategy::Fast), // level 1
        CParams::new(20, 15, 16, 1, MinMatch6, 0, Strategy::Fast), // level 2
        CParams::new(21, 16, 17, 1, MinMatch5, 0, Strategy::DFast), // level 3
        CParams::new(21, 18, 18, 1, MinMatch5, 0, Strategy::DFast), // level 4
        CParams::new(21, 18, 19, 3, MinMatch5, 2, Strategy::Greedy), // level 5
        CParams::new(21, 18, 19, 3, MinMatch5, 4, Strategy::Lazy), // level 6
        CParams::new(21, 19, 20, 4, MinMatch5, 8, Strategy::Lazy), // level 7
        CParams::new(21, 19, 20, 4, MinMatch5, 16, Strategy::Lazy2), // level 8
        CParams::new(22, 20, 21, 4, MinMatch5, 16, Strategy::Lazy2), // level 9
        CParams::new(22, 21, 22, 5, MinMatch5, 16, Strategy::Lazy2), // level 10
        CParams::new(22, 21, 22, 6, MinMatch5, 16, Strategy::Lazy2), // level 11
        CParams::new(22, 22, 23, 6, MinMatch5, 32, Strategy::Lazy2), // level 12
        CParams::new(22, 22, 22, 4, MinMatch5, 32, Strategy::BtLazy2), // level 13
        CParams::new(22, 22, 23, 5, MinMatch5, 32, Strategy::BtLazy2), // level 14
        CParams::new(22, 23, 23, 6, MinMatch5, 32, Strategy::BtLazy2), // level 15
        CParams::new(22, 22, 22, 5, MinMatch5, 48, Strategy::BtOpt), // level 16
        CParams::new(23, 23, 22, 5, MinMatch4, 64, Strategy::BtOpt), // level 17
        CParams::new(23, 23, 22, 6, MinMatch3, 64, Strategy::BtUltra), // level 18
        CParams::new(23, 24, 22, 7, MinMatch3, 256, Strategy::BtUltra2), // level 19
        CParams::new(25, 25, 23, 7, MinMatch3, 256, Strategy::BtUltra2), // level 20
        CParams::new(26, 26, 24, 7, MinMatch3, 512, Strategy::BtUltra2), // level 21
        CParams::new(27, 27, 25, 9, MinMatch3, 999, Strategy::BtUltra2), // level 22
    ],
    [
        // srcSize <= 256 KB
        CParams::new(18, 12, 13, 1, MinMatch5, 1, Strategy::Fast), // base for negative levels
        CParams::new(18, 13, 14, 1, MinMatch6, 0, Strategy::Fast), // level 1
        CParams::new(18, 14, 14, 1, MinMatch5, 0, Strategy::DFast), // level 2
        CParams::new(18, 16, 16, 1, MinMatch4, 0, Strategy::DFast), // level 3
        CParams::new(18, 16, 17, 3, MinMatch5, 2, Strategy::Greedy), // level 4
        CParams::new(18, 17, 18, 5, MinMatch5, 2, Strategy::Greedy), // level 5
        CParams::new(18, 18, 19, 3, MinMatch5, 4, Strategy::Lazy), // level 6
        CParams::new(18, 18, 19, 4, MinMatch4, 4, Strategy::Lazy), // level 7
        CParams::new(18, 18, 19, 4, MinMatch4, 8, Strategy::Lazy2), // level 8
        CParams::new(18, 18, 19, 5, MinMatch4, 8, Strategy::Lazy2), // level 9
        CParams::new(18, 18, 19, 6, MinMatch4, 8, Strategy::Lazy2), // level 10
        CParams::new(18, 18, 19, 5, MinMatch4, 12, Strategy::BtLazy2), // level 11
        CParams::new(18, 19, 19, 7, MinMatch4, 12, Strategy::BtLazy2), // level 12
        CParams::new(18, 18, 19, 4, MinMatch4, 16, Strategy::BtOpt), // level 13
        CParams::new(18, 18, 19, 4, MinMatch3, 32, Strategy::BtOpt), // level 14
        CParams::new(18, 18, 19, 6, MinMatch3, 128, Strategy::BtOpt), // level 15
        CParams::new(18, 19, 19, 6, MinMatch3, 128, Strategy::BtUltra), // level 16
        CParams::new(18, 19, 19, 8, MinMatch3, 256, Strategy::BtUltra), // level 17
        CParams::new(18, 19, 19, 6, MinMatch3, 128, Strategy::BtUltra2), // level 18
        CParams::new(18, 19, 19, 8, MinMatch3, 256, Strategy::BtUltra2), // level 19
        CParams::new(18, 19, 19, 10, MinMatch3, 512, Strategy::BtUltra2), // level 20
        CParams::new(18, 19, 19, 12, MinMatch3, 512, Strategy::BtUltra2), // level 21
        CParams::new(18, 19, 19, 13, MinMatch3, 999, Strategy::BtUltra2), // level 22
    ],
    [
        // srcSize <= 128 KB
        CParams::new(17, 12, 12, 1, MinMatch5, 1, Strategy::Fast), // base for negative levels
        CParams::new(17, 12, 13, 1, MinMatch6, 0, Strategy::Fast), // level 1
        CParams::new(17, 13, 15, 1, MinMatch5, 0, Strategy::Fast), // level 2
        CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::DFast), // level 3
        CParams::new(17, 17, 17, 2, MinMatch4, 0, Strategy::DFast), // level 4
        CParams::new(17, 16, 17, 3, MinMatch4, 2, Strategy::Greedy), // level 5
        CParams::new(17, 16, 17, 3, MinMatch4, 4, Strategy::Lazy), // level 6
        CParams::new(17, 16, 17, 3, MinMatch4, 8, Strategy::Lazy2), // level 7
        CParams::new(17, 16, 17, 4, MinMatch4, 8, Strategy::Lazy2), // level 8
        CParams::new(17, 16, 17, 5, MinMatch4, 8, Strategy::Lazy2), // level 9
        CParams::new(17, 16, 17, 6, MinMatch4, 8, Strategy::Lazy2), // level 10
        CParams::new(17, 17, 17, 5, MinMatch4, 8, Strategy::BtLazy2), // level 11
        CParams::new(17, 18, 17, 7, MinMatch4, 12, Strategy::BtLazy2), // level 12
        CParams::new(17, 18, 17, 3, MinMatch4, 12, Strategy::BtOpt), // level 13
        CParams::new(17, 18, 17, 4, MinMatch3, 32, Strategy::BtOpt), // level 14
        CParams::new(17, 18, 17, 6, MinMatch3, 256, Strategy::BtOpt), // level 15
        CParams::new(17, 18, 17, 6, MinMatch3, 128, Strategy::BtUltra), // level 16
        CParams::new(17, 18, 17, 8, MinMatch3, 256, Strategy::BtUltra), // level 17
        CParams::new(17, 18, 17, 10, MinMatch3, 512, Strategy::BtUltra), // level 18
        CParams::new(17, 18, 17, 5, MinMatch3, 256, Strategy::BtUltra2), // level 19
        CParams::new(17, 18, 17, 7, MinMatch3, 512, Strategy::BtUltra2), // level 20
        CParams::new(17, 18, 17, 9, MinMatch3, 512, Strategy::BtUltra2), // level 21
        CParams::new(17, 18, 17, 11, MinMatch3, 999, Strategy::BtUltra2), // level 22
    ],
    [
        // srcSize <= 16 KB
        CParams::new(14, 12, 13, 1, MinMatch5, 1, Strategy::Fast), // base for negative levels
        CParams::new(14, 14, 15, 1, MinMatch5, 0, Strategy::Fast), // level 1
        CParams::new(14, 14, 15, 1, MinMatch4, 0, Strategy::Fast), // level 2
        CParams::new(14, 14, 15, 2, MinMatch4, 0, Strategy::DFast), // level 3
        CParams::new(14, 14, 14, 4, MinMatch4, 2, Strategy::Greedy), // level 4
        CParams::new(14, 14, 14, 3, MinMatch4, 4, Strategy::Lazy), // level 5
        CParams::new(14, 14, 14, 4, MinMatch4, 8, Strategy::Lazy2), // level 6
        CParams::new(14, 14, 14, 6, MinMatch4, 8, Strategy::Lazy2), // level 7
        CParams::new(14, 14, 14, 8, MinMatch4, 8, Strategy::Lazy2), // level 8
        CParams::new(14, 15, 14, 5, MinMatch4, 8, Strategy::BtLazy2), // level 9
        CParams::new(14, 15, 14, 9, MinMatch4, 8, Strategy::BtLazy2), // level 10
        CParams::new(14, 15, 14, 3, MinMatch4, 12, Strategy::BtOpt), // level 11
        CParams::new(14, 15, 14, 4, MinMatch3, 24, Strategy::BtOpt), // level 12
        CParams::new(14, 15, 14, 5, MinMatch3, 32, Strategy::BtUltra), // level 13
        CParams::new(14, 15, 15, 6, MinMatch3, 64, Strategy::BtUltra), // level 14
        CParams::new(14, 15, 15, 7, MinMatch3, 256, Strategy::BtUltra), // level 15
        CParams::new(14, 15, 15, 5, MinMatch3, 48, Strategy::BtUltra2), // level 16
        CParams::new(14, 15, 15, 6, MinMatch3, 128, Strategy::BtUltra2), // level 17
        CParams::new(14, 15, 15, 7, MinMatch3, 256, Strategy::BtUltra2), // level 18
        CParams::new(14, 15, 15, 8, MinMatch3, 256, Strategy::BtUltra2), // level 19
        CParams::new(14, 15, 15, 8, MinMatch3, 512, Strategy::BtUltra2), // level 20
        CParams::new(14, 15, 15, 9, MinMatch3, 512, Strategy::BtUltra2), // level 21
        CParams::new(14, 15, 15, 10, MinMatch3, 999, Strategy::BtUltra2), // level 22
    ],
];

pub(crate) use crate::compress::consts::{BLOCKSIZE_MAX, WINDOWLOG_MAX, WINDOWLOG_MIN};
const HASHLOG_MIN: u32 = 6;
const HASHLOG_MAX: u32 = 30; // min(WINDOWLOG_MAX, 30): 30 on both platforms
const CHAINLOG_MIN: u32 = 6;
const CHAINLOG_MAX: u32 = if cfg!(target_pointer_width = "64") {
    30
} else {
    29
};
const SEARCHLOG_MIN: u32 = 1;
const SEARCHLOG_MAX: u32 = WINDOWLOG_MAX - 1;
const MINMATCH_MIN: MinMatch = MinMatch3;
const MINMATCH_MAX: MinMatch = MinMatch7;
const TARGETLENGTH_MIN: u32 = 0;
const TARGETLENGTH_MAX: u32 = BLOCKSIZE_MAX;

const ZSTD_CONTENTSIZE_UNKNOWN: u64 = u64::MAX;

pub(crate) fn clamp_params(mut c_params: CParams) -> CParams {
    c_params.window_log =
        nz_u32(u32::from(c_params.window_log.get()).clamp(WINDOWLOG_MIN, WINDOWLOG_MAX));
    c_params.chain_log =
        nz_u32(u32::from(c_params.chain_log.get()).clamp(CHAINLOG_MIN, CHAINLOG_MAX));
    c_params.hash_log = nz_u32(u32::from(c_params.hash_log.get()).clamp(HASHLOG_MIN, HASHLOG_MAX));
    c_params.search_log =
        nz_u32(u32::from(c_params.search_log.get()).clamp(SEARCHLOG_MIN, SEARCHLOG_MAX));
    c_params.min_match = c_params.min_match.clamp(MINMATCH_MIN, MINMATCH_MAX);
    c_params.target_length = c_params
        .target_length
        .clamp(TARGETLENGTH_MIN, TARGETLENGTH_MAX);
    c_params
}

/// C reference `ZSTD_cycleLog`: hashLog - {1 if strategy >= `BtLazy2`, else 0}.
pub(crate) fn cycle_log(hash_log: u8, strategy: Strategy) -> u32 {
    let bt_scale = u32::from(strategy >= Strategy::BtLazy2);
    u32::from(hash_log) - bt_scale
}

const fn row_size_to_table_id(r_size: u64) -> usize {
    let mut table_id = 0usize;
    if r_size <= 256 * 1024 {
        table_id += 1;
    }
    if r_size <= 128 * 1024 {
        table_id += 1;
    }
    if r_size <= 16 * 1024 {
        table_id += 1;
    }
    table_id
}

fn dict_and_window_log(window_log: u32, src_size: u64, dict_size: u64) -> u32 {
    if dict_size == 0 {
        return window_log;
    }
    let window_size = 1u64 << window_log;
    let dict_and_window_size = dict_size + window_size;
    let max_window_size = 1u64 << WINDOWLOG_MAX;
    if window_size >= dict_size + src_size {
        window_log
    } else if dict_and_window_size >= max_window_size {
        WINDOWLOG_MAX
    } else {
        highbit32(u32::try_from(dict_and_window_size).unwrap_or(u32::MAX) - 1) + 1
    }
}

pub(crate) fn adjust_cparams(mut c_params: CParams, src_size: u64, dict_size: u64) -> CParams {
    const MAX_WINDOW_RESIZE: u64 = 1u64 << 30;

    // Resize windowLog if the input is small enough.
    if src_size <= MAX_WINDOW_RESIZE && dict_size <= MAX_WINDOW_RESIZE {
        let t_size = src_size.saturating_add(dict_size);
        let hash_size_min = 1u32 << HASHLOG_MIN;
        let src_log = if t_size < u64::from(hash_size_min) {
            HASHLOG_MIN
        } else {
            highbit32(u32::try_from(t_size).unwrap_or(u32::MAX) - 1) + 1
        };
        if u32::from(c_params.window_log.get()) > src_log {
            c_params.window_log = nz_u32(src_log);
        }
    }
    if src_size != ZSTD_CONTENTSIZE_UNKNOWN {
        let dict_and_window_log =
            dict_and_window_log(u32::from(c_params.window_log.get()), src_size, dict_size);
        let cycle_log = cycle_log(c_params.chain_log.get(), c_params.strategy);
        if u32::from(c_params.hash_log.get()) > dict_and_window_log + 1 {
            c_params.hash_log = nz_u32(dict_and_window_log + 1);
        }
        if cycle_log > dict_and_window_log {
            c_params.chain_log =
                nz_u32(u32::from(c_params.chain_log.get().saturating_sub(
                    u8::try_from(cycle_log - dict_and_window_log).unwrap_or(u8::MAX),
                )));
        }
    }
    if u32::from(c_params.window_log.get()) < WINDOWLOG_MIN {
        c_params.window_log = nz_u32(WINDOWLOG_MIN);
    }

    // Conservatively assume row match finder is enabled (it only disables for
    // small sources; the clamp is the same).
    if row_match_finder_supported(c_params.strategy) {
        let row_log = u32::from(c_params.search_log.get()).clamp(4, 6);
        let max_row_hash_log = 32 - 8; // ZSTD_ROW_HASH_TAG_BITS = 8
        let max_hash_log = max_row_hash_log + row_log;
        if u32::from(c_params.hash_log.get()) > max_hash_log {
            c_params.hash_log = nz_u32(max_hash_log);
        }
    }

    c_params
}

/// True when the strategy supports the row match finder.
fn row_match_finder_supported(strategy: Strategy) -> bool {
    strategy >= Strategy::Greedy && strategy <= Strategy::Lazy2
}

/// C `kWindowLogLowerBound` for the row match finder (non-Linux-kernel builds):
/// the row match finder is used iff `windowLog > 14`.
const ROW_MATCH_FINDER_WINDOW_LOG_BOUND: u32 = 14;

/// Mirrors C `ZSTD_resolveRowMatchFinderMode`: given an initial mode
/// (`None` = auto, `Some(true)` = enable, `Some(false)` = disable) and the
/// strategy/window log, returns whether the row match finder is used.
/// Auto mode enables the row match finder iff the strategy supports it and
/// `windowLog > 14` (strictly greater; btlazy2 and below never use it).
pub(crate) fn resolve_row_match_finder(
    mode: Option<bool>,
    strategy: Strategy,
    window_log: u32,
) -> bool {
    if let Some(m) = mode {
        return m;
    }
    row_match_finder_supported(strategy) && window_log > ROW_MATCH_FINDER_WINDOW_LOG_BOUND
}

/// Faithful port of the C `ZSTD_getCParams_internal` + `ZSTD_adjustCParams_internal`
/// for the no-dictionary, single-source case.
///
/// `level == 0` selects the default level; negative levels use the "baseline"
/// (row 0) table entry with `targetLength = -clampedCompressionLevel`;
/// `src_size == 0` means "unknown" (as in `ZSTD_getCParams`).
///
/// # Errors
///
/// Returns `Error::InvalidLevel` when `level` is outside the accepted range.
pub fn params_for_level_and_size(
    level: i32,
    src_size: u64,
    window_log_override: Option<NonZeroU8>,
    strategy_override: Option<Strategy>,
    dict_size: u64,
    overrides: ParamOverrides,
) -> Result<CParams, Error> {
    let ParamOverrides {
        hash_log: hash_log_override,
        chain_log: chain_log_override,
        search_log: search_log_override,
        min_match: min_match_override,
        target_length: target_length_override,
        ..
    } = overrides;
    validate_level(level)?;

    // `src_size == 0` means unknown (as in `ZSTD_getCParams`).
    // `r_size` is only used to select the table row (`ZSTD_getCParamRowSize`);
    // `adjust_cparams` receives the original hint, not `r_size`.
    let effective_src_size = if src_size == 0 {
        ZSTD_CONTENTSIZE_UNKNOWN
    } else {
        src_size
    };
    let r_size = if effective_src_size == ZSTD_CONTENTSIZE_UNKNOWN {
        if dict_size == 0 {
            ZSTD_CONTENTSIZE_UNKNOWN
        } else {
            // Unknown hint + dict: C adds 500 and wraps past `u64::MAX`.
            effective_src_size.wrapping_add(dict_size).wrapping_add(500)
        }
    } else {
        src_size.saturating_add(dict_size)
    };

    let table_id = if r_size == ZSTD_CONTENTSIZE_UNKNOWN {
        0
    } else {
        row_size_to_table_id(r_size)
    };

    let row = if level == 0 {
        DEFAULT_COMPRESSION_LEVEL
    } else {
        level.clamp(0, 22)
    };

    let mut c_params = CLEVEL_TABLE[table_id][usize::try_from(row).unwrap_or(0)];

    if level < 0 {
        let clamped = level.max(-(i32::try_from(BLOCKSIZE_MAX).unwrap_or(0)));
        c_params.target_length = (-clamped).cast_unsigned();
    }

    if let Some(log) = window_log_override {
        c_params.window_log = log;
    }
    if let Some(log) = hash_log_override {
        c_params.hash_log = log;
    }
    if let Some(log) = chain_log_override {
        c_params.chain_log = log;
    }
    if let Some(log) = search_log_override {
        c_params.search_log = log;
    }
    if let Some(mm) = min_match_override {
        c_params.min_match = mm;
    }
    if let Some(tl) = target_length_override {
        c_params.target_length = tl;
    }
    if let Some(strategy) = strategy_override {
        c_params.strategy = strategy;
    }

    Ok(adjust_cparams(
        clamp_params(c_params),
        effective_src_size,
        dict_size,
    ))
}

/// `CDict` parameters: the table row is selected from the dictionary size
/// alone (unknown source hint + 500), and `ZSTD_adjustCParams_internal` in
/// `ZSTD_cpm_createCDict` mode assumes a small source (513 bytes). The
/// caller replaces `window_log` with the main context's window log (C
/// `ZSTD_resetCCtx_byCopyingCDict`).
/// For a raw dictionary (C `ZSTD_createCDict_advanced2` via
/// `ZSTD_initLocalDict`), the level row is first adjusted with its base
/// strategy, then the explicit overrides are applied and adjusted again —
/// so a strategy override with a smaller `cycleLog` (e.g. `BtUltra`) does
/// not undo the base-strategy chain shrink. For a prepared dictionary,
/// the caller passes the full level-derived `cParams` as overrides, so a
/// single adjust after applying the overrides is faithful.
pub(crate) fn cdict_params_for_level(
    level: i32,
    dict_size: u64,
    window_log_override: Option<NonZeroU8>,
    strategy_override: Option<Strategy>,
    overrides: ParamOverrides,
    is_raw: bool,
) -> Result<CParams, Error> {
    let ParamOverrides {
        hash_log: hash_log_override,
        chain_log: chain_log_override,
        search_log: search_log_override,
        min_match: min_match_override,
        target_length: target_length_override,
        ..
    } = overrides;
    validate_level(level)?;
    let table_id = row_size_to_table_id(dict_size.saturating_add(500));
    let row = if level == 0 {
        DEFAULT_COMPRESSION_LEVEL
    } else {
        level.clamp(0, 22)
    };
    let mut c_params = CLEVEL_TABLE[table_id][usize::try_from(row).unwrap_or(0)];
    if level < 0 {
        let clamped = level.max(-(i32::try_from(BLOCKSIZE_MAX).unwrap_or(0)));
        c_params.target_length = (-clamped).cast_unsigned();
    }
    let apply_overrides = |mut p: CParams| -> CParams {
        if let Some(log) = window_log_override {
            p.window_log = log;
        }
        if let Some(log) = hash_log_override {
            p.hash_log = log;
        }
        if let Some(log) = chain_log_override {
            p.chain_log = log;
        }
        if let Some(log) = search_log_override {
            p.search_log = log;
        }
        if let Some(mm) = min_match_override {
            p.min_match = mm;
        }
        if let Some(tl) = target_length_override {
            p.target_length = tl;
        }
        if let Some(strategy) = strategy_override {
            p.strategy = strategy;
        }
        p
    };
    if is_raw {
        c_params = adjust_cparams(clamp_params(c_params), 513, dict_size);
        c_params = apply_overrides(c_params);
        Ok(adjust_cparams(clamp_params(c_params), 513, dict_size))
    } else {
        Ok(adjust_cparams(
            clamp_params(apply_overrides(c_params)),
            513,
            dict_size,
        ))
    }
}

/// `AttachDict` cutoff for a strategy (C `attachDictSizeCutoffs`).
pub(crate) const fn attach_dict_cutoff(strategy: Strategy) -> u64 {
    match strategy {
        Strategy::DFast => 16 * 1024,
        Strategy::Fast | Strategy::BtUltra | Strategy::BtUltra2 => 8 * 1024,
        _ => 32 * 1024,
    }
}

/// Main-context parameters for the attachDict path (C
/// `ZSTD_resetCCtx_byAttachingCDict`): start from the `CDict` parameters,
/// then adjust for the source only (`dictSize = 0` in `ZSTD_cpm_attachDict`).
/// C restores `windowLog` from the pre-attach `params.cParams` after the
/// adjust, so the CDict-derived (dict-size) window must not leak into the
/// main context.
pub(crate) fn attach_main_params_for_level(
    level: i32,
    pledged_src_size: u64,
    dict_size: u64,
    window_log_override: Option<NonZeroU8>,
    strategy_override: Option<Strategy>,
    overrides: ParamOverrides,
    is_raw: bool,
) -> Result<CParams, Error> {
    let cdict = cdict_params_for_level(
        level,
        dict_size,
        window_log_override,
        strategy_override,
        overrides,
        is_raw,
    )?;
    let mut main = adjust_cparams(clamp_params(cdict), pledged_src_size, 0);
    // Restore `windowLog` as in `ZSTD_resetCCtx_byAttachingCDict`
    // (`params.cParams.windowLog`): the source-only parameters (dictSize
    // = 0, as in `ZSTD_cpm_attachDict`) for the pledged source size.
    let restored = params_for_level_and_size(
        level,
        pledged_src_size,
        window_log_override,
        strategy_override,
        0,
        overrides,
    )?;
    main.window_log = restored.window_log;
    Ok(main)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_constants_follow_target_pointer_width() {
        // C zstd.h: WINDOWLOG_MAX 31/30, CHAINLOG_MAX 30/29,
        // SEARCHLOG_MAX = WINDOWLOG_MAX - 1, HASHLOG_MAX 30 on both.
        if cfg!(target_pointer_width = "64") {
            assert_eq!(WINDOWLOG_MAX, 31);
            assert_eq!(CHAINLOG_MAX, 30);
            assert_eq!(SEARCHLOG_MAX, 30);
        } else {
            assert_eq!(WINDOWLOG_MAX, 30);
            assert_eq!(CHAINLOG_MAX, 29);
            assert_eq!(SEARCHLOG_MAX, 29);
        }
        assert_eq!(HASHLOG_MAX, 30); // 30 on both platforms
    }

    #[test]
    fn clamp_params_clamps_to_platform_maxima() {
        let clamped = clamp_params(CParams::new(31, 30, 30, 30, MinMatch3, 0, Strategy::Fast));
        assert_eq!(
            clamped.window_log,
            nz(u8::try_from(WINDOWLOG_MAX).unwrap_or(1))
        );
        assert_eq!(
            clamped.chain_log,
            nz(u8::try_from(CHAINLOG_MAX).unwrap_or(1))
        );
        assert_eq!(clamped.hash_log, nz(u8::try_from(HASHLOG_MAX).unwrap_or(1)));
        assert_eq!(
            clamped.search_log,
            nz(u8::try_from(SEARCHLOG_MAX).unwrap_or(1))
        );
    }

    #[test]
    fn cparams_new_sets_all_fields() {
        let p = CParams::new(19, 12, 13, 1, MinMatch6, 1, Strategy::Fast);
        assert_eq!(p.window_log, nz(19));
        assert_eq!(p.chain_log, nz(12));
        assert_eq!(p.hash_log, nz(13));
        assert_eq!(p.search_log, nz(1));
        assert_eq!(p.min_match, MinMatch6);
        assert_eq!(p.target_length, 1);
        assert_eq!(p.strategy, Strategy::Fast);
    }

    #[test]
    fn level_zero_uses_default() {
        let a =
            params_for_level_and_size(0, 8192, None, None, 0, ParamOverrides::default()).unwrap();
        let b = params_for_level_and_size(
            DEFAULT_COMPRESSION_LEVEL,
            8192,
            None,
            None,
            0,
            ParamOverrides::default(),
        )
        .unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn rejects_out_of_range() {
        assert!(
            params_for_level_and_size(23, 1024, None, None, 0, ParamOverrides::default()).is_err()
        );
        assert!(
            params_for_level_and_size(-131_073, 1024, None, None, 0, ParamOverrides::default())
                .is_err()
        );
    }

    #[test]
    fn small_source_uses_small_table() {
        // 8192-byte source -> <= 16 KB table row 3.
        let p =
            params_for_level_and_size(3, 8192, None, None, 0, ParamOverrides::default()).unwrap();
        assert_eq!(p.window_log, nz(13)); // srcLog = 13 after windowLog resize
        assert_eq!(p.strategy, Strategy::DFast);
    }

    #[test]
    fn window_log_override_respected_and_resized() {
        let p =
            params_for_level_and_size(3, 8192, Some(nz(17)), None, 0, ParamOverrides::default())
                .unwrap();
        assert_eq!(p.window_log, nz(13)); // srcLog = 13 resizes windowLog 17 -> 13
    }

    #[test]
    fn negative_level_uses_target_length() {
        let p =
            params_for_level_and_size(-1, 8192, None, None, 0, ParamOverrides::default()).unwrap();
        assert_eq!(p.strategy, Strategy::Fast);
        assert_eq!(p.target_length, 1);
    }

    #[test]
    fn audit_l3_64kib_matches_c_libzstd() {
        // 64 KiB source, level 3 -> <= 128 KB row, adjust per ZSTD_adjustCParams.
        let p =
            params_for_level_and_size(3, 65536, None, None, 0, ParamOverrides::default()).unwrap();
        assert_eq!(p.window_log, nz(16));
        assert_eq!(p.chain_log, nz(15));
        assert_eq!(p.hash_log, nz(16));
        assert_eq!(p.search_log, nz(2));
        assert_eq!(p.min_match, MinMatch5);
        assert_eq!(p.target_length, 0);
        assert_eq!(p.strategy, Strategy::DFast);
    }

    #[test]
    fn audit_l3_512kib_matches_c_libzstd() {
        // 512 KiB source, level 3 -> default row (> 256 KiB), adjust per C.
        let p = params_for_level_and_size(3, 524_288, None, None, 0, ParamOverrides::default())
            .unwrap();
        assert_eq!(p.window_log, nz(19));
        assert_eq!(p.chain_log, nz(16));
        assert_eq!(p.hash_log, nz(17));
        assert_eq!(p.search_log, nz(1));
        assert_eq!(p.min_match, MinMatch5);
        assert_eq!(p.target_length, 0);
        assert_eq!(p.strategy, Strategy::DFast);
    }

    #[test]
    fn audit_l9_64kib_matches_c_libzstd() {
        // 64 KiB source, level 9 -> <= 128 KB row, adjust per C.
        let p =
            params_for_level_and_size(9, 65536, None, None, 0, ParamOverrides::default()).unwrap();
        assert_eq!(p.window_log, nz(16));
        assert_eq!(p.chain_log, nz(16));
        assert_eq!(p.hash_log, nz(17));
        assert_eq!(p.search_log, nz(5));
        assert_eq!(p.min_match, MinMatch4);
        assert_eq!(p.target_length, 8);
        assert_eq!(p.strategy, Strategy::Lazy2);
    }

    #[test]
    fn audit_l9_512kib_matches_c_libzstd() {
        // 512 KiB source, level 9 -> default row (> 256 KiB), adjust per C.
        let p = params_for_level_and_size(9, 524_288, None, None, 0, ParamOverrides::default())
            .unwrap();
        assert_eq!(p.window_log, nz(19));
        assert_eq!(p.chain_log, nz(19));
        assert_eq!(p.hash_log, nz(20));
        assert_eq!(p.search_log, nz(4));
        assert_eq!(p.min_match, MinMatch5);
        assert_eq!(p.target_length, 16);
        assert_eq!(p.strategy, Strategy::Lazy2);
    }

    #[test]
    fn dict_size_counted_once_l3_small_src() {
        // src=1024, dict=16384: rSize=17408 selects the <=128 KB row, and
        // adjust uses src+dict once (17408), so windowLog resizes 17 -> 15.
        let p = params_for_level_and_size(3, 1024, None, None, 16384, ParamOverrides::default())
            .unwrap();
        assert_eq!(p.window_log, nz(15));
        assert_eq!(p.chain_log, nz(15));
        assert_eq!(p.hash_log, nz(16));
    }

    #[test]
    fn dict_size_counted_once_l22_small_src() {
        // src=1024, dict=16384: window 19 -> 15, hash 19 -> 16, chain 19 -> 16
        // (cycleLog 18 reduced by dictAndWindowLog 15).
        let p = params_for_level_and_size(22, 1024, None, None, 16384, ParamOverrides::default())
            .unwrap();
        assert_eq!(p.window_log, nz(15));
        assert_eq!(p.chain_log, nz(16));
        assert_eq!(p.hash_log, nz(16));
    }

    #[test]
    fn unknown_src_with_dict_l3() {
        // src=0 means unknown: adjust skips window resize and dictAndWindow,
        // so the <=128 KB row windowLog 17 is preserved.
        let p =
            params_for_level_and_size(3, 0, None, None, 16384, ParamOverrides::default()).unwrap();
        assert_eq!(p.window_log, nz(17));
        assert_eq!(p.chain_log, nz(15));
        assert_eq!(p.hash_log, nz(16));
    }

    #[test]
    fn unknown_src_with_dict_wraps_row_size() {
        // Unknown + dict=15885: rSize wraps to dict+499 (=16384), selecting
        // the <=16 KB row; adjust with UNKNOWN preserves windowLog 14.
        let p =
            params_for_level_and_size(22, 0, None, None, 15885, ParamOverrides::default()).unwrap();
        assert_eq!(p.window_log, nz(14));
        assert_eq!(p.chain_log, nz(15));
        assert_eq!(p.hash_log, nz(15));
    }

    #[test]
    fn levels_select_distinct_params() {
        let fast =
            params_for_level_and_size(1, 8192, None, None, 0, ParamOverrides::default()).unwrap();
        let default =
            params_for_level_and_size(3, 8192, None, None, 0, ParamOverrides::default()).unwrap();
        let high =
            params_for_level_and_size(10, 8192, None, None, 0, ParamOverrides::default()).unwrap();
        assert_ne!(fast, default);
        assert_ne!(default, high);
        assert_ne!(fast, high);
    }

    #[test]
    fn row_match_finder_resolution_auto_mode() {
        for s in [Strategy::Greedy, Strategy::Lazy, Strategy::Lazy2] {
            assert!(
                resolve_row_match_finder(None, s, 15),
                "{s:?} w15 auto -> row"
            );
            assert!(
                resolve_row_match_finder(None, s, 17),
                "{s:?} w17 auto -> row"
            );
            assert!(
                !resolve_row_match_finder(None, s, 14),
                "{s:?} w14 auto -> column"
            );
            assert!(
                !resolve_row_match_finder(None, s, 13),
                "{s:?} w13 auto -> column"
            );
        }
        // btlazy2 (and Fast/DFast/btopt+) never enable the row match finder.
        for s in [
            Strategy::BtLazy2,
            Strategy::Fast,
            Strategy::DFast,
            Strategy::BtOpt,
        ] {
            assert!(
                !resolve_row_match_finder(None, s, 17),
                "{s:?} auto -> column"
            );
        }
    }

    #[test]
    fn row_match_finder_resolution_explicit_mode_passthrough() {
        // Explicit modes pass through as-is, mirroring C `return mode;`.
        assert!(resolve_row_match_finder(Some(true), Strategy::Greedy, 10));
        assert!(!resolve_row_match_finder(Some(false), Strategy::Greedy, 20));
        // btlazy2 with explicit enable passes through per C (documented divergence:
        // btlazy2 has no row variant in C; callers must not enable it).
        assert!(resolve_row_match_finder(Some(true), Strategy::BtLazy2, 17));
    }

    #[test]
    fn cycle_log_subtracts_one_at_bt_lazy2_and_above() {
        assert_eq!(cycle_log(16, Strategy::Fast), 16);
        assert_eq!(cycle_log(16, Strategy::Lazy2), 16);
        assert_eq!(cycle_log(16, Strategy::BtLazy2), 15);
        assert_eq!(cycle_log(16, Strategy::BtUltra2), 15);
    }

    #[test]
    fn row_match_finder_supported_strategies() {
        assert!(row_match_finder_supported(Strategy::Greedy));
        assert!(row_match_finder_supported(Strategy::Lazy));
        assert!(row_match_finder_supported(Strategy::Lazy2));
        assert!(!row_match_finder_supported(Strategy::BtLazy2));
        assert!(!row_match_finder_supported(Strategy::Fast));
        assert!(!row_match_finder_supported(Strategy::DFast));
    }

    #[test]
    fn attach_main_restores_window_log_from_source_only_params() {
        // L3/DFast, dict 4096, pledged 16384, window override 17: the
        // CDict window is 13 (dict-size adjust), but C
        // `ZSTD_resetCCtx_byAttachingCDict` restores the source-only
        // window (16384 -> srcLog 14) after the adjust.
        let main = attach_main_params_for_level(
            3,
            16384,
            4096,
            Some(nz(17)),
            Some(Strategy::DFast),
            ParamOverrides::default(),
            false,
        )
        .unwrap();
        assert_eq!(main.window_log, nz(14));
        // Hash/chain/min-match stay CDict-derived.
        assert_eq!(main.hash_log, nz(14));
        assert_eq!(main.chain_log, nz(13));
        assert_eq!(main.min_match, MinMatch4);
    }

    #[test]
    fn attach_main_min_match_equals_dict_min_match() {
        // `adjust_cparams` never changes `min_match`, and the main
        // attach parameters are derived from the CDict parameters, so
        // the dict and main `min_match` always agree in the attach path
        // (C `dictMatchState` lookups use the main `mls` against
        // CDict tables built with the same value).
        let dict = cdict_params_for_level(
            3,
            4096,
            Some(nz(17)),
            Some(Strategy::DFast),
            ParamOverrides::default(),
            false,
        )
        .unwrap();
        let main = attach_main_params_for_level(
            3,
            16384,
            4096,
            Some(nz(17)),
            Some(Strategy::DFast),
            ParamOverrides::default(),
            false,
        )
        .unwrap();
        assert_eq!(main.min_match, dict.min_match);
    }
}
