//! Parameter types for the stream `Encoder`/`Decoder`, mirroring zstd-rs
//! (`zstd_safe::CParameter` / `zstd_safe::DParameter`).
//!
//! Experimental API note: the `Format` variant (`FrameFormat`) is exposed unconditionally in
//! rustdz. zstd-rs gates this behind an `experimental` feature; rustdz keeps it always
//! available (documented, not a behavior divergence).

use crate::error::Error;

pub use crate::compress::strategy::Strategy;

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
}

/// Bounds for the [`HashLog`]/[`ChainLog`]/[`SearchLog`]/[`MinMatch`]/[`TargetLength`]/
/// [`LdmHashLog`]/[`LdmMinMatch`]/[`LdmBucketSizeLog`]/[`LdmHashRateLog`] parameters,
/// mirroring C [`ZSTD_cParam_getBounds`](https://github.com/facebook/zstd)
/// (`zstd.h`, 64-bit `size_t`). `0` is the default value for all of them in C
/// (not rejected); `TargetLength` bounds include 0.
pub(crate) const fn validate_cparam_bounds(parameter: CParameter, value: u32) -> Result<(), Error> {
    if value == 0 {
        // 0 = default for all of the above parameters in C.
        return Ok(());
    }
    let (min, max) = match parameter {
        CParameter::HashLog(_) | CParameter::ChainLog(_) | CParameter::LdmHashLog(_) => {
            (6, 30) // ZSTD_HASHLOG_MIN / MAX (LDM shares the bounds)
        }
        CParameter::SearchLog(_) => (1, 30), // ZSTD_SEARCHLOG_MIN / MAX
        CParameter::MinMatch(_) => (3, 7), // ZSTD_MINMATCH_MIN / MAX (strategy-dependent bounds not enforced)
        CParameter::TargetLength(_) => (0, 131_072), // ZSTD_TARGETLENGTH_MIN / MAX (= ZSTD_BLOCKSIZE_MAX)
        CParameter::LdmMinMatch(_) => (4, 4096),     // ZSTD_LDM_MINMATCH_MIN / MAX
        CParameter::LdmBucketSizeLog(_) => (1, 8),   // ZSTD_LDM_BUCKETSIZELOG_MIN / MAX
        CParameter::LdmHashRateLog(_) => (0, 25), // ZSTD_LDM_HASHRATELOG_MIN / MAX (WINDOWLOG_MAX - HASHLOG_MIN)
        _ => {
            return Err(Error::InvalidArgument(
                "unknown cparam for bounds validation",
            ));
        }
    };
    if value < min || value > max {
        return Err(Error::InvalidArgument("param out of bounds"));
    }
    Ok(())
}

/// Validates that `level` is within the accepted compression level range.
pub(crate) fn validate_level(level: i32) -> Result<(), Error> {
    if !crate::compression_level_range().contains(&level) {
        return Err(Error::InvalidLevel(level));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn strategy_is_ordered_and_hashable() {
        use std::collections::HashSet;
        assert!(Strategy::Fast < Strategy::BtUltra2);
        assert!(Strategy::Greedy < Strategy::Lazy2);
        assert!(Strategy::BtUltra2 > Strategy::BtUltra);
        let set = HashSet::from([Strategy::BtOpt]);
        assert!(set.contains(&Strategy::BtOpt));
    }
}
