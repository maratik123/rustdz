//! Level-derived encoder parameters (Phase 3, subtask 3.1.6).
//!
//! Mirrors the spirit of the C reference's `ZSTD_getCParams`: a compression
//! level selects match-finding and coding parameters. Only the parameters
//! that visibly change the output are derived here; full C parameter
//! derivation is out of scope.

use crate::DEFAULT_COMPRESSION_LEVEL;
use crate::error::Error;

/// Parameters derived from a compression level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LevelParams {
    /// Hash table bits for match finding.
    pub hash_bits: u32,
    /// Minimum match length accepted by match finding.
    pub min_match: usize,
}

/// Derives encoder parameters from a compression level.
///
/// Level 0 means "default" (same as the default level), matching zstd's
/// semantics. Out-of-range levels are rejected.
///
/// # Errors
///
/// Returns `Error::InvalidLevel` when `level` is outside the accepted range.
pub(crate) fn params_for_level(level: i32) -> Result<LevelParams, Error> {
    if !crate::compression_level_range().contains(&level) {
        return Err(Error::InvalidLevel(level));
    }
    let level = if level == 0 {
        DEFAULT_COMPRESSION_LEVEL
    } else {
        level
    };
    let (hash_bits, min_match) = match level {
        // Negative levels and level 1 are "fast": coarse hash, longer minimum match.
        -131_072..=1 => (7, 4),
        2..=3 => (8, 3),
        4..=12 => (9, 3),
        _ => (10, 3),
    };
    Ok(LevelParams {
        hash_bits,
        min_match,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn level_zero_uses_default() {
        assert_eq!(
            params_for_level(0).unwrap(),
            params_for_level(DEFAULT_COMPRESSION_LEVEL).unwrap()
        );
    }

    #[test]
    fn rejects_out_of_range() {
        assert_matches!(params_for_level(23), Err(Error::InvalidLevel(23)));
        assert_matches!(
            params_for_level(-131_073),
            Err(Error::InvalidLevel(-131_073))
        );
    }

    #[test]
    fn levels_select_distinct_params() {
        let fast = params_for_level(-1).unwrap();
        let default = params_for_level(3).unwrap();
        let high = params_for_level(10).unwrap();
        assert_ne!(fast, default);
        assert_ne!(default, high);
        assert_ne!(fast, high);
    }
}
