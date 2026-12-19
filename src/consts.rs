//! Shared magic constants (crate-internal).

pub(crate) const MAX_NB_BLOCK_SPLITS: usize = 196;
pub(crate) const MIN_SEQUENCES_BLOCK_SPLITTING: usize = 300;

// Split-plan fingerprint constants (C reference hash table).
pub(crate) const HASHLENGTH: usize = 2;
pub(crate) const HASHLOG_MAX: u32 = 10;
pub(crate) const HASHTABLESIZE: usize = 1 << HASHLOG_MAX;

// Sequences section FSE table logs and code maxima (C reference).
pub(crate) const LL_FSE_LOG: u32 = 9;
pub(crate) const ML_FSE_LOG: u32 = 9;
pub(crate) const OF_FSE_LOG: u32 = 8;
pub(crate) const MAXLL: usize = 35;
pub(crate) const MAXOF: usize = 31;
pub(crate) const MAXML: usize = 52;

// Mirrors C `ZSTD_WINDOW_START_INDEX`: the window base points 2 bytes before
// the first frame byte. Window-relative offsets = raw position + 2.
pub(crate) const WINDOW_START_INDEX: u32 = 2;
