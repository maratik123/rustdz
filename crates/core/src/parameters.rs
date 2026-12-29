//! Parameter types for the stream `Encoder`/`Decoder`, mirroring zstd-rs
//! (`zstd_safe::CParameter` / `zstd_safe::DParameter`).
//!
//! Experimental API note: the `Format` variant (`FrameFormat`) is exposed unconditionally in
//! rustdz. zstd-rs gates this behind an `experimental` feature; rustdz keeps it always
//! available (documented, not a behavior divergence).

use crate::error::Error;

/// Compression strategies, matching the C reference `ZSTD_strategy`. In zstd-rs this is
/// exposed as the C FFI enum and gated behind `experimental`; rustdz exposes it
/// unconditionally as a dedicated enum.
///
/// IMPORTANT: this enum is **0-based** in rustdz (Fast = 0 … `BtUltra2` = 8), whereas the C
/// reference `ZSTD_strategy` is **1-based** (`ZSTD_fast = 1` … `ZSTD_btultra2 = 9`). When
/// comparing against the C implementation (e.g. `ZSTD_compressionLevel` → strategy mapping),
/// add 1 to the rustdz discriminant.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Strategy {
    /// `ZSTD_fast`.
    Fast,
    /// `ZSTD_dfast`.
    DFast,
    /// `ZSTD_greedy`.
    Greedy,
    /// `ZSTD_lazy`.
    Lazy,
    /// `ZSTD_lazy2`.
    Lazy2,
    /// `ZSTD_btlazy2`.
    BtLazy2,
    /// `ZSTD_btopt`.
    BtOpt,
    /// `ZSTD_btultra`.
    BtUltra,
    /// `ZSTD_btultra2`.
    BtUltra2,
}

/// Frame format toggle, mirroring `zstd_safe::FrameFormat`. Experimental/unstable API
/// (always available in rustdz; zstd-rs gates behind an `experimental` feature).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFormat {
    /// Regular zstd format (4-byte magic prefix).
    One,
    /// Skip the 4-byte magic prefix.
    Magicless,
}

/// A compression parameter, mirroring `zstd_safe::CParameter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CParameter {
    /// Target compressed block size (0 = no constraint).
    TargetCBlockSize(u32),
    /// Compression level to use.
    CompressionLevel(i32),
    /// Maximum allowed back-reference distance (log of the window size).
    WindowLog(u32),
    /// Hash table size (log).
    HashLog(u32),
    /// Chain table size (log).
    ChainLog(u32),
    /// Search depth (log).
    SearchLog(u32),
    /// Minimum match length.
    MinMatch(u32),
    /// Target length.
    TargetLength(u32),
    /// Compression strategy (experimental/unstable exposure in zstd-rs; always available in rustdz).
    Strategy(Strategy),
    /// Whether long-distance matching is enabled.
    EnableLongDistanceMatching(bool),
    /// LDM hash table size (log).
    LdmHashLog(u32),
    /// LDM minimum match length.
    LdmMinMatch(u32),
    /// LDM bucket size (log).
    LdmBucketSizeLog(u32),
    /// LDM hash rate (log).
    LdmHashRateLog(u32),
    /// Whether the frame records the content size.
    ContentSizeFlag(bool),
    /// Whether the frame records the content checksum.
    ChecksumFlag(bool),
    /// Whether the frame records the dictionary ID.
    DictIdFlag(bool),
    /// Job size in bytes.
    JobSize(u32),
    /// Overlap size in log.
    OverlapSizeLog(u32),
    /// Frame format toggle. Experimental (always available in rustdz; zstd-rs gates behind
    /// an `experimental` feature).
    Format(FrameFormat),
    /// Use the caller-supplied input buffer directly (C `ZSTD_c_stableInBuffer`).
    /// Stored only in B.3.2b; the buffered compressor is deferred (B.3.3).
    StableInBuffer(bool),
    /// Use the caller-supplied output buffer directly (C `ZSTD_c_stableOutBuffer`).
    /// Stored only in B.3.2b; the buffered compressor is deferred (B.3.3).
    StableOutBuffer(bool),
    /// User's best guess of the source size (C `ZSTD_c_srcSizeHint`).
    /// Stored only in B.3.2b; the whole-frame path resolves params from
    /// `data.len()`, so it has no effect there.
    SrcSizeHint(u32),
    /// Maximum regenerated block size (C `ZSTD_c_maxBlockSize`).
    /// 0 = default (`ZSTD_BLOCKSIZE_MAX`); otherwise 1024..=131072.
    MaxBlockSize(u32),
}

/// A decompression parameter, mirroring `zstd_safe::DParameter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DParameter {
    /// Maximum allowed back-reference distance (log of the window size).
    WindowLogMax(u32),
    /// Frame format toggle. Experimental (always available in rustdz; zstd-rs gates behind
    /// an `experimental` feature).
    Format(FrameFormat),
    /// Use the caller-supplied output buffer directly (C `ZSTD_d_stableOutBuffer`).
    /// Stored only in B.3.2b; enforced by the internal `BufferedDecompressor`.
    StableOutBuffer(bool),
    /// Maximum regenerated block size (C `ZSTD_d_maxBlockSize`).
    /// 0 = default; otherwise 1024..=131072. Enforced by `IncrementalDecoder`.
    MaxBlockSize(u32),
}

pub(crate) use crate::compress::consts::WINDOWLOG_MAX;
/// C `ZSTD_HASHLOG_MAX`: `min(WINDOWLOG_MAX, 30)` — 30 on both platforms.
pub(crate) const HASHLOG_MAX: u32 = 30;
/// C `ZSTD_CHAINLOG_MAX`: 30 on 64-bit, 29 on 32-bit (`zstd.h`).
pub(crate) const CHAINLOG_MAX: u32 = if cfg!(target_pointer_width = "64") {
    30
} else {
    29
};
/// C `ZSTD_SEARCHLOG_MAX`: `WINDOWLOG_MAX - 1`.
pub(crate) const SEARCHLOG_MAX: u32 = WINDOWLOG_MAX - 1;
/// C `ZSTD_LDM_HASHRATELOG_MAX`: `WINDOWLOG_MAX - ZSTD_HASHLOG_MIN` (6).
pub(crate) const LDM_HASHRATELOG_MAX: u32 = WINDOWLOG_MAX - 6;

/// Bounds for the [`HashLog`]/[`ChainLog`]/[`SearchLog`]/[`MinMatch`]/[`TargetLength`]/
///
/// [`LdmHashLog`]/[`LdmMinMatch`]/[`LdmBucketSizeLog`]/[`LdmHashRateLog`] parameters,
/// mirroring C [`ZSTD_cParam_getBounds`](https://github.com/facebook/zstd)
/// (`zstd.h`; maxima follow the platform-dependent `WINDOWLOG_MAX`).
/// `0` is the default value for all of them in C (not rejected);
/// `TargetLength` bounds include 0.
/// # Errors
///
/// Returns `Error::InvalidArgument` for an unknown parameter or a value out of bounds.
pub fn validate_cparam_bounds(parameter: CParameter, value: u32) -> Result<(), Error> {
    if value == 0 {
        // 0 = default for all of the above parameters in C.
        return Ok(());
    }
    let (min, max) = match parameter {
        CParameter::HashLog(_) | CParameter::LdmHashLog(_) => {
            (6, HASHLOG_MAX) // ZSTD_HASHLOG_MIN / MAX (LDM shares the bounds)
        }
        CParameter::ChainLog(_) => (6, CHAINLOG_MAX), // ZSTD_CHAINLOG_MIN / MAX
        CParameter::SearchLog(_) => (1, SEARCHLOG_MAX), // ZSTD_SEARCHLOG_MIN / MAX
        CParameter::MinMatch(_) => (3, 7), // ZSTD_MINMATCH_MIN / MAX (strategy-dependent bounds not enforced)
        CParameter::TargetLength(_) => (0, crate::compress::consts::BLOCKSIZE_MAX), // ZSTD_TARGETLENGTH_MIN / MAX (= ZSTD_BLOCKSIZE_MAX)
        CParameter::LdmMinMatch(_) => (4, 4096), // ZSTD_LDM_MINMATCH_MIN / MAX
        CParameter::LdmBucketSizeLog(_) => (1, 8), // ZSTD_LDM_BUCKETSIZELOG_MIN / MAX
        CParameter::LdmHashRateLog(_) => (0, LDM_HASHRATELOG_MAX), // ZSTD_LDM_HASHRATELOG_MIN / MAX
        _ => {
            return Err(Error::InvalidArgument(
                "unknown cparam for bounds validation",
            ));
        }
    };
    if !(min..=max).contains(&value) {
        return Err(Error::InvalidArgument("param out of bounds"));
    }
    Ok(())
}

/// Validates that `level` is within the accepted compression level range.
/// # Errors
///
/// Returns `Error::InvalidLevel` when `level` is outside the accepted range.
pub fn validate_level(level: i32) -> Result<(), Error> {
    if !crate::compression_level_range().contains(&level) {
        return Err(Error::InvalidLevel(level));
    }
    Ok(())
}

/// C `ZSTD_BLOCKSIZE_MAX_MIN` (1 KiB): the minimum valid `maxBlockSize`.
pub(crate) const MAX_BLOCK_SIZE_MIN: u32 = 1024;

/// Validates `maxBlockSize`: 0 selects the default (`ZSTD_BLOCKSIZE_MAX`),
/// otherwise the value must be in `1024..=131072`.
/// # Errors
///
/// Returns `Error::InvalidArgument` when the value is neither `0` nor in `1024..=131072`.
pub fn validate_max_block_size(value: u32) -> Result<(), Error> {
    if value == 0 || (MAX_BLOCK_SIZE_MIN..=crate::compress::consts::BLOCKSIZE_MAX).contains(&value)
    {
        Ok(())
    } else {
        Err(Error::InvalidArgument("max block size out of bounds"))
    }
}

/// Validates `srcSizeHint`: `0..=INT_MAX` (C bounds).
/// # Errors
///
/// Returns `Error::InvalidArgument` when the value exceeds `i32::MAX`.
pub const fn validate_src_size_hint(value: u32) -> Result<(), Error> {
    if value <= i32::MAX as u32 {
        Ok(())
    } else {
        Err(Error::InvalidArgument("src size hint out of bounds"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn bound_constants_follow_target_pointer_width() {
        // C zstd.h: 31/30 (window), 30/29 (chain), WINDOWLOG_MAX-1 (search),
        // WINDOWLOG_MAX-6 (LDM hash rate); HASHLOG_MAX is 30 on both.
        if cfg!(target_pointer_width = "64") {
            assert_eq!(WINDOWLOG_MAX, 31);
            assert_eq!(CHAINLOG_MAX, 30);
            assert_eq!(SEARCHLOG_MAX, 30);
            assert_eq!(LDM_HASHRATELOG_MAX, 25);
        } else {
            assert_eq!(WINDOWLOG_MAX, 30);
            assert_eq!(CHAINLOG_MAX, 29);
            assert_eq!(SEARCHLOG_MAX, 29);
            assert_eq!(LDM_HASHRATELOG_MAX, 24);
        }
        assert_eq!(HASHLOG_MAX, 30); // 30 on both platforms
    }

    #[test]
    fn validate_cparam_bounds_chainlog_max_is_platform_dependent() {
        let max = if cfg!(target_pointer_width = "64") {
            30
        } else {
            29
        };
        assert_matches!(
            validate_cparam_bounds(CParameter::ChainLog(max), max),
            Ok(())
        );
        assert_matches!(
            validate_cparam_bounds(CParameter::ChainLog(max + 1), max + 1),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: param out of bounds"
        );
    }

    #[test]
    fn validate_cparam_bounds_searchlog_max_is_platform_dependent() {
        let max = if cfg!(target_pointer_width = "64") {
            30
        } else {
            29
        };
        assert_matches!(
            validate_cparam_bounds(CParameter::SearchLog(max), max),
            Ok(())
        );
        assert_matches!(
            validate_cparam_bounds(CParameter::SearchLog(max + 1), max + 1),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: param out of bounds"
        );
    }

    #[test]
    fn validate_cparam_bounds_ldm_hash_rate_log_max_is_platform_dependent() {
        let max = if cfg!(target_pointer_width = "64") {
            25
        } else {
            24
        };
        assert_matches!(
            validate_cparam_bounds(CParameter::LdmHashRateLog(max), max),
            Ok(())
        );
        assert_matches!(
            validate_cparam_bounds(CParameter::LdmHashRateLog(max + 1), max + 1),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: param out of bounds"
        );
    }

    #[test]
    fn validate_cparam_bounds_hashlog_max_is_30_on_both_platforms() {
        assert_matches!(validate_cparam_bounds(CParameter::HashLog(30), 30), Ok(()));
        assert_matches!(
            validate_cparam_bounds(CParameter::HashLog(31), 31),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: param out of bounds"
        );
        assert_matches!(
            validate_cparam_bounds(CParameter::LdmHashLog(30), 30),
            Ok(())
        );
        assert_matches!(
            validate_cparam_bounds(CParameter::LdmHashLog(31), 31),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: param out of bounds"
        );
    }

    #[test]
    fn parameters_are_copy_debug_eq() {
        let p = CParameter::WindowLog(12);
        let q = p;
        assert_eq!(p, q);
        assert_eq!(p, CParameter::WindowLog(12));
        assert_ne!(p, CParameter::WindowLog(13));
        let d = DParameter::WindowLogMax(12);
        assert_eq!(d, DParameter::WindowLogMax(12));
        assert_ne!(d, DParameter::Format(FrameFormat::One));
    }

    #[test]
    fn validate_max_block_size_bounds() {
        // C: 0 = default, 1 KiB..128 KiB (`ZSTD_BLOCKSIZE_MAX_MIN` .. `BLOCKSIZE_MAX`).
        assert_matches!(validate_max_block_size(0), Ok(()));
        assert_matches!(validate_max_block_size(512), Err(Error::InvalidArgument(_)));
        assert_matches!(
            validate_max_block_size(1023),
            Err(Error::InvalidArgument(_))
        );
        assert_matches!(validate_max_block_size(1024), Ok(()));
        assert_matches!(validate_max_block_size(131_072), Ok(()));
        assert_matches!(
            validate_max_block_size(131_073),
            Err(Error::InvalidArgument(_))
        );
    }

    #[test]
    fn validate_src_size_hint_bounds() {
        // C: 0..=INT_MAX.
        assert_matches!(validate_src_size_hint(0), Ok(()));
        assert_matches!(validate_src_size_hint(1000), Ok(()));
        assert_matches!(validate_src_size_hint(i32::MAX as u32), Ok(()));
        assert_matches!(
            validate_src_size_hint(i32::MAX as u32 + 1),
            Err(Error::InvalidArgument(_))
        );
    }

    #[test]
    fn strategy_is_ordered_and_hashable() {
        use std::collections::HashSet;
        assert!(Strategy::Fast < Strategy::BtUltra2);
        assert!(Strategy::Greedy < Strategy::Lazy2);
        assert!(Strategy::BtUltra2 > Strategy::BtUltra);
        let set = HashSet::from([Strategy::BtOpt]);
        assert!(set.contains(&Strategy::BtOpt));
    }
}
