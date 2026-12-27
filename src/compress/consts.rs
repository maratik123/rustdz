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

// C `ZSTD_BLOCKSIZE_MAX` (1 << 17): maximum regenerated size of a block.
pub(crate) const BLOCKSIZE_MAX: u32 = 1 << 17;

// C `ZSTD_WINDOWLOG_MIN` / `ZSTD_WINDOWLOG_MAX` (31 on 64-bit, 30 on 32-bit).
pub(crate) const WINDOWLOG_MIN: u32 = 10;
pub(crate) const WINDOWLOG_MAX: u32 = if cfg!(target_pointer_width = "64") {
    31
} else {
    30
};

// Bytes read by a hash lookup (`ZSTD_HASH_READ_SIZE` in the C matchfinders).
pub(crate) const HASH_READ_SIZE: usize = 8;

// C `ZSTD_OPT_NUM` (1 << 12): number of optimal stretch entries.
pub(crate) const ZSTD_OPT_NUM: usize = 1 << 12;

// FSE table-log bounds and default (C `FSE_MIN/MAX/DEFAULT_TABLELOG`).
pub(crate) const FSE_MIN_TABLELOG: u8 = 5;
pub(crate) const FSE_MAX_TABLELOG: u8 = 12;
pub(crate) const FSE_DEFAULT_TABLELOG: u8 = 11;
