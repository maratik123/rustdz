//! Long distance matching (Phase 5) — port of `zstd_ldm.c` gear hash helpers
//! and of the `ZSTD_optLdm_*` helpers from `zstd_opt.c` (5.6.1.1 / 5.6.1.2).
//! No enablement yet — see docs/5.6.1.3.

use crate::parameters::Strategy;

mod block;
mod generate;
mod hash;
mod search;

pub(crate) use block::{LdmBlockCtx, ldm_block_compress};
pub(crate) use generate::{
    OptLdm, RawSeqStore, generate_sequences, opt_get_next_match_and_update_seq_store,
    opt_ldm_process_match_candidate, opt_ldm_skip_raw_seq_store_bytes, window_update,
};
pub(crate) use hash::{LdState, LdmParams};

pub(crate) use hash::{LDM_BATCH_SIZE, LdEntry, gear_feed, gear_init, insert_entry};

#[cfg(test)]
pub(crate) use generate::{
    RawSeq, ldm_reduce_table, opt_ldm_maybe_add_match, window_correct_overflow,
};
#[cfg(test)]
pub(crate) use hash::{GEAR_TAB, RollingHashState, gear_reset};

/// mirrors C `ZSTD_resolveEnableLdm` (`zstd_compress.c`).
pub(crate) fn resolve_enable_ldm(strategy: Strategy, window_log: u32) -> bool {
    strategy >= Strategy::BtOpt && window_log >= 27
}

#[cfg(test)]
mod tests;
