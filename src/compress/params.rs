//! Compression parameters, faithful port of the C reference
//! `ZSTD_getCParams` (`clevels.h` table + `ZSTD_getCParams_internal` +
//! `ZSTD_adjustCParams_internal` + `ZSTD_clampCParams`).

use crate::DEFAULT_COMPRESSION_LEVEL;
use crate::error::Error;

/// Compression strategies, matching the C reference `ZSTD_strategy` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Strategy {
    Fast,
    DFast,
    Greedy,
    Lazy,
    Lazy2,
    BtLazy2,
    BtOpt,
    BtUltra,
    BtUltra2,
}

impl Strategy {
    /// Sort key for strategy comparisons (higher = stronger).
    pub(crate) const fn order(self) -> u8 {
        match self {
            Self::Fast => 1,
            Self::DFast => 2,
            Self::Greedy => 3,
            Self::Lazy => 4,
            Self::Lazy2 => 5,
            Self::BtLazy2 => 6,
            Self::BtOpt => 7,
            Self::BtUltra => 8,
            Self::BtUltra2 => 9,
        }
    }
}

/// Mirrors the C reference `ZSTD_compressionParameters`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CParams {
    pub window_log: u32,
    pub chain_log: u32,
    pub hash_log: u32,
    pub search_log: u32,
    pub min_match: u32,
    pub target_length: u32,
    pub strategy: Strategy,
}

/// Pre-defined compression level parameters (`ZSTD_defaultCParameters`,
/// `clevels.h`). Each row is `[W, C, H, S, L, TL]`.
const CLEVEL_TABLE: [[[u32; 6]; 23]; 4] = [
    [
        // srcSize > 256 KB ("default")
        [19, 12, 13, 1, 6, 1],   // base for negative levels
        [19, 13, 14, 1, 7, 0],   // level 1
        [20, 15, 16, 1, 6, 0],   // level 2
        [21, 16, 17, 1, 5, 0],   // level 3
        [21, 18, 18, 1, 5, 0],   // level 4
        [21, 18, 19, 3, 5, 2],   // level 5
        [21, 18, 19, 3, 5, 4],   // level 6
        [21, 19, 20, 4, 5, 8],   // level 7
        [21, 19, 20, 4, 5, 16],  // level 8
        [22, 20, 21, 4, 5, 16],  // level 9
        [22, 21, 22, 5, 5, 16],  // level 10
        [22, 21, 22, 6, 5, 16],  // level 11
        [22, 22, 23, 6, 5, 32],  // level 12
        [22, 22, 22, 4, 5, 32],  // level 13
        [22, 22, 23, 5, 5, 32],  // level 14
        [22, 23, 23, 6, 5, 32],  // level 15
        [22, 22, 22, 5, 5, 48],  // level 16
        [23, 23, 22, 5, 4, 64],  // level 17
        [23, 23, 22, 6, 3, 64],  // level 18
        [23, 24, 22, 7, 3, 256], // level 19
        [25, 25, 23, 7, 3, 256], // level 20
        [26, 26, 24, 7, 3, 512], // level 21
        [27, 27, 25, 9, 3, 999], // level 22
    ],
    [
        // srcSize <= 256 KB
        [18, 12, 13, 1, 5, 1],    // base for negative levels
        [18, 13, 14, 1, 6, 0],    // level 1
        [18, 14, 14, 1, 5, 0],    // level 2
        [18, 16, 16, 1, 4, 0],    // level 3
        [18, 16, 17, 3, 5, 2],    // level 4
        [18, 17, 18, 5, 5, 2],    // level 5
        [18, 18, 19, 3, 5, 4],    // level 6
        [18, 18, 19, 4, 4, 4],    // level 7
        [18, 18, 19, 4, 4, 8],    // level 8
        [18, 18, 19, 5, 4, 8],    // level 9
        [18, 18, 19, 6, 4, 8],    // level 10
        [18, 18, 19, 5, 4, 12],   // level 11
        [18, 19, 19, 7, 4, 12],   // level 12
        [18, 18, 19, 4, 4, 16],   // level 13
        [18, 18, 19, 4, 3, 32],   // level 14
        [18, 18, 19, 6, 3, 128],  // level 15
        [18, 19, 19, 6, 3, 128],  // level 16
        [18, 19, 19, 8, 3, 256],  // level 17
        [18, 19, 19, 6, 3, 128],  // level 18
        [18, 19, 19, 8, 3, 256],  // level 19
        [18, 19, 19, 10, 3, 512], // level 20
        [18, 19, 19, 12, 3, 512], // level 21
        [18, 19, 19, 13, 3, 999], // level 22
    ],
    [
        // srcSize <= 128 KB
        [17, 12, 12, 1, 5, 1],    // base for negative levels
        [17, 12, 13, 1, 6, 0],    // level 1
        [17, 13, 15, 1, 5, 0],    // level 2
        [17, 15, 16, 2, 5, 0],    // level 3
        [17, 17, 17, 2, 4, 0],    // level 4
        [17, 16, 17, 3, 4, 2],    // level 5
        [17, 16, 17, 3, 4, 4],    // level 6
        [17, 16, 17, 3, 4, 8],    // level 7
        [17, 16, 17, 4, 4, 8],    // level 8
        [17, 16, 17, 5, 4, 8],    // level 9
        [17, 16, 17, 6, 4, 8],    // level 10
        [17, 17, 17, 5, 4, 8],    // level 11
        [17, 18, 17, 7, 4, 12],   // level 12
        [17, 18, 17, 3, 4, 12],   // level 13
        [17, 18, 17, 4, 3, 32],   // level 14
        [17, 18, 17, 6, 3, 256],  // level 15
        [17, 18, 17, 6, 3, 128],  // level 16
        [17, 18, 17, 8, 3, 256],  // level 17
        [17, 18, 17, 10, 3, 512], // level 18
        [17, 18, 17, 5, 3, 256],  // level 19
        [17, 18, 17, 7, 3, 512],  // level 20
        [17, 18, 17, 9, 3, 512],  // level 21
        [17, 18, 17, 11, 3, 999], // level 22
    ],
    [
        // srcSize <= 16 KB
        [14, 12, 13, 1, 5, 1],    // base for negative levels
        [14, 14, 15, 1, 5, 0],    // level 1
        [14, 14, 15, 1, 4, 0],    // level 2
        [14, 14, 15, 2, 4, 0],    // level 3
        [14, 14, 14, 4, 4, 2],    // level 4
        [14, 14, 14, 3, 4, 4],    // level 5
        [14, 14, 14, 4, 4, 8],    // level 6
        [14, 14, 14, 6, 4, 8],    // level 7
        [14, 14, 14, 8, 4, 8],    // level 8
        [14, 15, 14, 5, 4, 8],    // level 9
        [14, 15, 14, 9, 4, 8],    // level 10
        [14, 15, 14, 3, 4, 12],   // level 11
        [14, 15, 14, 4, 3, 24],   // level 12
        [14, 15, 14, 5, 3, 32],   // level 13
        [14, 15, 15, 6, 3, 64],   // level 14
        [14, 15, 15, 7, 3, 256],  // level 15
        [14, 15, 15, 5, 3, 48],   // level 16
        [14, 15, 15, 6, 3, 128],  // level 17
        [14, 15, 15, 7, 3, 256],  // level 18
        [14, 15, 15, 8, 3, 256],  // level 19
        [14, 15, 15, 8, 3, 512],  // level 20
        [14, 15, 15, 9, 3, 512],  // level 21
        [14, 15, 15, 10, 3, 999], // level 22
    ],
];

const STRATEGY_TABLE: [[Strategy; 23]; 4] = [
    [
        Strategy::Fast,
        Strategy::Fast,
        Strategy::Fast,
        Strategy::DFast,
        Strategy::DFast,
        Strategy::Greedy,
        Strategy::Lazy,
        Strategy::Lazy,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::BtLazy2,
        Strategy::BtLazy2,
        Strategy::BtLazy2,
        Strategy::BtOpt,
        Strategy::BtOpt,
        Strategy::BtUltra,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
    ],
    [
        Strategy::Fast,
        Strategy::Fast,
        Strategy::DFast,
        Strategy::DFast,
        Strategy::Greedy,
        Strategy::Greedy,
        Strategy::Lazy,
        Strategy::Lazy,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::BtLazy2,
        Strategy::BtLazy2,
        Strategy::BtOpt,
        Strategy::BtOpt,
        Strategy::BtOpt,
        Strategy::BtUltra,
        Strategy::BtUltra,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
    ],
    [
        Strategy::Fast,
        Strategy::Fast,
        Strategy::Fast,
        Strategy::DFast,
        Strategy::DFast,
        Strategy::Greedy,
        Strategy::Lazy,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::BtLazy2,
        Strategy::BtLazy2,
        Strategy::BtOpt,
        Strategy::BtOpt,
        Strategy::BtOpt,
        Strategy::BtUltra,
        Strategy::BtUltra,
        Strategy::BtUltra,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
    ],
    [
        Strategy::Fast,
        Strategy::Fast,
        Strategy::Fast,
        Strategy::DFast,
        Strategy::Greedy,
        Strategy::Lazy,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::Lazy2,
        Strategy::BtLazy2,
        Strategy::BtLazy2,
        Strategy::BtOpt,
        Strategy::BtOpt,
        Strategy::BtUltra,
        Strategy::BtUltra,
        Strategy::BtUltra,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
        Strategy::BtUltra2,
    ],
];

// Bound constants (zstd.h / zstd_internal.h, 64-bit size_t).
pub(crate) const WINDOWLOG_MIN: u32 = 10;
pub(crate) const WINDOWLOG_MAX: u32 = 31;
const HASHLOG_MIN: u32 = 6;
const HASHLOG_MAX: u32 = 30;
const CHAINLOG_MIN: u32 = 6;
const CHAINLOG_MAX: u32 = 30;
const SEARCHLOG_MIN: u32 = 1;
const SEARCHLOG_MAX: u32 = 30; // WINDOWLOG_MAX - 1
const MINMATCH_MIN: u32 = 3;
const MINMATCH_MAX: u32 = 7;
const TARGETLENGTH_MIN: u32 = 0;
const TARGETLENGTH_MAX: u32 = 131_072;
const STRATEGY_MIN: u32 = 1;
const STRATEGY_MAX: u32 = 9;

const ZSTD_CONTENTSIZE_UNKNOWN: u64 = u64::MAX;

fn clamp_params(mut c_params: CParams) -> CParams {
    c_params.window_log = c_params.window_log.clamp(WINDOWLOG_MIN, WINDOWLOG_MAX);
    c_params.chain_log = c_params.chain_log.clamp(CHAINLOG_MIN, CHAINLOG_MAX);
    c_params.hash_log = c_params.hash_log.clamp(HASHLOG_MIN, HASHLOG_MAX);
    c_params.search_log = c_params.search_log.clamp(SEARCHLOG_MIN, SEARCHLOG_MAX);
    c_params.min_match = c_params.min_match.clamp(MINMATCH_MIN, MINMATCH_MAX);
    c_params.target_length = c_params
        .target_length
        .clamp(TARGETLENGTH_MIN, TARGETLENGTH_MAX);
    let strategy = u32::from(c_params.strategy.order());
    let strategy = strategy.clamp(STRATEGY_MIN, STRATEGY_MAX);
    c_params.strategy = Strategy::from_order(strategy);
    c_params
}

impl Strategy {
    /// Maps the public `parameters::Strategy` enum onto the internal one (same order).
    pub(crate) const fn from_public(s: crate::parameters::Strategy) -> Self {
        match s {
            crate::parameters::Strategy::Fast => Self::Fast,
            crate::parameters::Strategy::DFast => Self::DFast,
            crate::parameters::Strategy::Greedy => Self::Greedy,
            crate::parameters::Strategy::Lazy => Self::Lazy,
            crate::parameters::Strategy::Lazy2 => Self::Lazy2,
            crate::parameters::Strategy::BtLazy2 => Self::BtLazy2,
            crate::parameters::Strategy::BtOpt => Self::BtOpt,
            crate::parameters::Strategy::BtUltra => Self::BtUltra,
            crate::parameters::Strategy::BtUltra2 => Self::BtUltra2,
        }
    }

    const fn from_order(order: u32) -> Self {
        match order {
            1 => Self::Fast,
            2 => Self::DFast,
            3 => Self::Greedy,
            4 => Self::Lazy,
            5 => Self::Lazy2,
            6 => Self::BtLazy2,
            7 => Self::BtOpt,
            8 => Self::BtUltra,
            _ => Self::BtUltra2,
        }
    }
}

const fn highbit32(val: u32) -> u32 {
    // C: 31 - leading zeros = floor(log2(val)); val must be non-zero.
    val.ilog2()
}

fn cycle_log(hash_log: u32, strategy: Strategy) -> u32 {
    let bt_scale = u32::from(strategy.order() >= Strategy::BtLazy2.order());
    hash_log - bt_scale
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

const WINDOWLOG_ABSOLUTE_MIN: u32 = 10;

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

fn adjust_cparams(mut c_params: CParams, src_size: u64) -> CParams {
    const MAX_WINDOW_RESIZE: u64 = 1u64 << 30;

    // Resize windowLog if the input is small enough.
    if src_size <= MAX_WINDOW_RESIZE {
        let t_size = src_size; // no dictionary: tSize = srcSize + dictSize
        let hash_size_min = 1u32 << HASHLOG_MIN;
        let src_log = if t_size < u64::from(hash_size_min) {
            HASHLOG_MIN
        } else {
            highbit32(u32::try_from(t_size).unwrap_or(u32::MAX) - 1) + 1
        };
        if c_params.window_log > src_log {
            c_params.window_log = src_log;
        }
    }
    if src_size != ZSTD_CONTENTSIZE_UNKNOWN {
        let dict_and_window_log = dict_and_window_log(c_params.window_log, src_size, 0);
        let cycle_log = cycle_log(c_params.chain_log, c_params.strategy);
        if c_params.hash_log > dict_and_window_log + 1 {
            c_params.hash_log = dict_and_window_log + 1;
        }
        if cycle_log > dict_and_window_log {
            c_params.chain_log = c_params
                .chain_log
                .saturating_sub(cycle_log - dict_and_window_log);
        }
    }
    if c_params.window_log < WINDOWLOG_ABSOLUTE_MIN {
        c_params.window_log = WINDOWLOG_ABSOLUTE_MIN;
    }

    // Conservatively assume row match finder is enabled (it only disables for
    // small sources; the clamp is the same).
    if row_match_finder_supported(c_params.strategy) {
        let row_log = c_params.search_log.clamp(4, 6);
        let max_row_hash_log = 32 - 8; // ZSTD_ROW_HASH_TAG_BITS = 8
        let max_hash_log = max_row_hash_log + row_log;
        if c_params.hash_log > max_hash_log {
            c_params.hash_log = max_hash_log;
        }
    }

    c_params
}

/// True when the strategy supports the row match finder.
const fn row_match_finder_supported(strategy: Strategy) -> bool {
    (strategy.order() >= Strategy::Greedy.order()) && (strategy.order() <= Strategy::Lazy2.order())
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
fn params_for_level_and_size(
    level: i32,
    src_size: u64,
    window_log_override: u32,
) -> Result<CParams, Error> {
    if !crate::compression_level_range().contains(&level) {
        return Err(Error::InvalidLevel(level));
    }

    // Resize rows to the "effective" source size as in the C reference.
    let r_size = if src_size == 0 {
        ZSTD_CONTENTSIZE_UNKNOWN
    } else {
        src_size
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

    let cp = CLEVEL_TABLE[table_id][usize::try_from(row).unwrap_or(0)];
    let strategy = STRATEGY_TABLE[table_id][usize::try_from(row).unwrap_or(0)];
    let mut c_params = CParams {
        window_log: cp[0],
        chain_log: cp[1],
        hash_log: cp[2],
        search_log: cp[3],
        min_match: cp[4],
        target_length: cp[5],
        strategy,
    };

    if level < 0 {
        let clamped = level.max(-131_072);
        c_params.target_length = (-clamped).cast_unsigned();
    }

    if window_log_override != 0 {
        c_params.window_log = window_log_override;
    }

    Ok(adjust_cparams(clamp_params(c_params), r_size))
}

/// Params with an explicit window log override (as passed via `ZSTD_c_windowLog`
/// in the C reference). An override of 0 means "use the C default".
pub(crate) fn params_for_level_with_window(
    level: i32,
    src_size: usize,
    window_log: u32,
) -> Result<CParams, Error> {
    params_for_level_and_size(level, src_size as u64, window_log)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_zero_uses_default() {
        let a = params_for_level_with_window(0, 8192, 0).unwrap();
        let b = params_for_level_with_window(DEFAULT_COMPRESSION_LEVEL, 8192, 0).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn rejects_out_of_range() {
        assert!(params_for_level_with_window(23, 1024, 0).is_err());
        assert!(params_for_level_with_window(-131_073, 1024, 0).is_err());
    }

    #[test]
    fn small_source_uses_small_table() {
        // 8192-byte source -> <= 16 KB table row 3.
        let p = params_for_level_with_window(3, 8192, 0).unwrap();
        assert_eq!(p.window_log, 13); // srcLog = 13 after windowLog resize
        assert_eq!(p.strategy, Strategy::DFast);
    }

    #[test]
    fn window_log_override_respected_and_resized() {
        let p = params_for_level_with_window(3, 8192, 17).unwrap();
        assert_eq!(p.window_log, 13); // srcLog = 13 resizes windowLog 17 -> 13
    }

    #[test]
    fn negative_level_uses_target_length() {
        let p = params_for_level_with_window(-1, 8192, 0).unwrap();
        assert_eq!(p.strategy, Strategy::Fast);
        assert_eq!(p.target_length, 1);
    }

    #[test]
    fn levels_select_distinct_params() {
        let fast = params_for_level_with_window(1, 8192, 0).unwrap();
        let default = params_for_level_with_window(3, 8192, 0).unwrap();
        let high = params_for_level_with_window(10, 8192, 0).unwrap();
        assert_ne!(fast, default);
        assert_ne!(default, high);
        assert_ne!(fast, high);
    }
}
