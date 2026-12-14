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

impl Strategy {
    /// Sort key for strategy comparisons (higher = stronger), mirroring the C reference
    /// `ZSTD_strategy` order (Fast=1 .. BtUltra2=9). Used as the numeric value in C-derived
    /// parameter logic; not part of the public API surface.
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
    /// Number of worker threads (0 = calling thread).
    NbWorkers(u32),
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
        let s = Strategy::BtOpt;
        assert!(Strategy::Fast < Strategy::BtUltra2);
        assert!(Strategy::Greedy < Strategy::Lazy2);
        assert!(Strategy::BtUltra2 > Strategy::BtUltra);
        let mut set = HashSet::new();
        set.insert(s);
        assert!(set.contains(&Strategy::BtOpt));
        assert_eq!(Strategy::BtUltra.order(), 8);
    }
}
