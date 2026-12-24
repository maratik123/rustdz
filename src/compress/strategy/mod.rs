pub(crate) mod btlazy2;
mod btopt_finder;
pub(crate) mod btopt_price;
pub(crate) mod btopt_sequences;
mod common;
pub(crate) mod double_fast;
pub(crate) mod fast;
pub(crate) mod greedy;
pub(crate) mod greedy_row;
pub(crate) mod lazy;
pub(crate) mod lazy2;
pub(crate) mod lazy_row;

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
