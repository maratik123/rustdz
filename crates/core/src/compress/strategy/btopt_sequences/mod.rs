//! BtOpt/BtUltra sequence builder (subtask 3.1.8.7c / 3.1.8.8) — faithful port
//! of the noDict branch of `ZSTD_compressBlock_opt_generic` (`zstd_opt.c`):
//! repcode history (`ZSTD_updateRep` / `ZSTD_newRep`), the forward pass over
//! the price table, the `_shortestPath` reverse pass that rewrites stretches
//! into sequences, and `ZSTD_updateStats` / `ZSTD_setBasePrices` after each
//! stored sequence.
//!
//! LDM helpers (`ZSTD_optLdm_*`) are intentionally omitted: for the noDict
//! path `ms->optLdmSeqStore` is NULL, so `optLdm.seqStore` is a null store and
//! every LDM call is a no-op. The `with1literal` match+1-literal improvement
//! is ported only for optLevel >= 1 (`BtUltra` uses optLevel 2); optLevel 0
//! (`BtOpt`) skips it, matching the C reference.
//!
//! Contract mirrors `btlazy2_sequences`: `(literals, sequences)` where
//! `literals` is the concatenation of every stored sequence's literal run
//! plus the final `data[anchor..iend]` run, and each `CompressSeq` carries
//! the raw C `offBase` (1..3 for repcodes, `offset + 3` for plain offsets).

pub(crate) mod emit;
pub(crate) mod entry;
pub(crate) mod opt;

pub(crate) use entry::{
    BtOptShared, BtUltra2FrameInput, BtoptFrameInput, btopt_sequences_frame,
    btultra2_sequences_frame,
};

#[cfg(test)]
pub(crate) use entry::{btopt_sequences, btultra2_sequences};

#[cfg(test)]
pub(crate) use emit::{LdmStoreInput, ldm_store_for};

#[cfg(test)]
mod tests;
