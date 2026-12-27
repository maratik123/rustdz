//! Long distance matching (Phase 5) — port of `zstd_ldm.c` gear hash helpers
//! and of the `ZSTD_optLdm_*` helpers from `zstd_opt.c` (5.6.1.1 / 5.6.1.2).
//! Enabled by default via `resolve_enable_ldm` (BtOpt-and-stronger + window log >= 27);
//! overridable through `FrameSettings::enable_ldm`.

use crate::parameters::Strategy;
pub(crate) use block::{LdmBlockCtx, ldm_block_compress, ldm_store_for_block};
pub(crate) use generate::{
    OptLdm, RawSeqStore, fill_dict_hash_table, generate_sequences,
    opt_get_next_match_and_update_seq_store, opt_ldm_process_match_candidate,
    opt_ldm_skip_raw_seq_store_bytes, window_update,
};
#[cfg(test)]
pub(crate) use generate::{
    RawSeq, ldm_reduce_table, opt_ldm_maybe_add_match, window_correct_overflow,
};
#[cfg(test)]
pub(crate) use hash::{GEAR_TAB, RollingHashState, gear_reset};
#[cfg(test)]
pub(crate) use hash::{LDM_BATCH_SIZE, LdEntry, gear_feed, gear_init, insert_entry};
pub(crate) use hash::{LdState, LdmParams};
#[cfg(test)]
pub(crate) use search::{BucketSearchParams, find_best};
use std::num::NonZeroU8;

mod block;
mod generate;
mod hash;
mod search;

/// Explicit LDM parameter overrides (`None` = derived from `CParams`).
/// Bounds come from C `ZSTD_cParam_getBounds` (see `docs/9.1.2-bounds-audit.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LdmOverrides {
    pub hash_log: Option<NonZeroU8>,
    pub bucket_size_log: Option<NonZeroU8>,
    pub min_match: Option<u32>,
    pub hash_rate_log: Option<NonZeroU8>,
}

/// mirrors C `ZSTD_resolveEnableLdm` (`zstd_compress.c`).
pub(crate) fn resolve_enable_ldm(strategy: Strategy, window_log: u32) -> bool {
    strategy >= Strategy::BtOpt && window_log >= 27
}

#[cfg(test)]
mod tests;
