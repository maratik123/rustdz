//! Double-fast matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_doubleFast_noDict_generic` (`zstd_double_fast.c`,
//! `ZSTD_dfast = 2`).
//!
//! Unlike the fast path, the double-fast path searches two positions per
//! iteration (ip and ip1), uses `kStepIncr = 1 << kSearchStrength` (256) and
//! two hash tables (long: hashLog / 8 bytes; small: chainLog / minMatch). No
//! chain table. It returns sequences carrying the raw C `offBase` values
//! (1..3 for repcodes, `offset + 3` for plain offsets).

pub(crate) mod hash;
pub(crate) mod match_search;
pub(crate) mod run;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use hash::{dict_long_lookup, dict_small_lookup};
#[cfg(test)]
pub(crate) use match_search::DoubleFastState;
#[cfg(test)]
pub(crate) use run::{DoubleFastInitInput, init_double_fast_state};
pub(crate) use run::{clamp_rep_offsets, double_fast_sequences};

use crate::common::{REP_START, RepStartType};
use crate::compress::block::PrevHufTable;
use crate::compress::params::CParams;
use crate::compress::sequences::FseEntropy;
use crate::workspace::{EntropyScratch, SequenceScratch};

/// Shared, frame-level double-fast state. The C reference keeps the hash
/// tables and repcodes in the match state across blocks within a frame, so a
/// match may point back into a previous block of the same frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DoubleFastShared {
    pub(crate) offset: RepStartType,
    offset_saved: [u32; 2],
    pub(crate) initialized: bool,
}

impl Default for DoubleFastShared {
    fn default() -> Self {
        Self {
            offset: REP_START,
            offset_saved: [0, 0],
            initialized: false,
        }
    }
}

impl DoubleFastShared {
    /// The rep history handed to the next block (raw offsets as stored by the matcher).
    #[cfg(test)]
    pub(crate) const fn rep_history(&self) -> [u32; 2] {
        [self.offset[0], self.offset[1]]
    }
}

/// Entry flags for a double-fast segment: whether it is the first block,
/// whether the prefix is a real dictionary, and whether dictionary tables
/// are attached separately. All three govern the segment's init/finish
/// treatment of the prefix.
pub(crate) struct DoubleFastSegmentFlags {
    pub(crate) first_block: bool,
    pub(crate) dict_prefix: bool,
    pub(crate) attach: bool,
}

/// Shared segment inputs for a double-fast pass (frame range + per-job tables
/// + scratch buffers), grouping the per-segment threading arguments.
pub(crate) struct DoubleFastSegmentInput<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) block_start: usize,
    pub(crate) block_end: usize,
    pub(crate) prefix_len: usize,
    pub(crate) params: &'a CParams,
    pub(crate) long_table: &'a mut Vec<u32>,
    pub(crate) small_table: &'a mut Vec<u32>,
    pub(crate) shared: &'a mut DoubleFastShared,
    pub(crate) max_block_size: usize,
    pub(crate) entropy: &'a mut EntropyScratch,
    pub(crate) seq_scratch: &'a mut SequenceScratch,
    pub(crate) probe_body: &'a mut Vec<u8>,
    /// Previous-block entropy tables, as `finish_compressed` would use them
    /// for this block. The probe replays the same encoding, so it must see
    /// the same tables instead of `None`/`default`.
    pub(crate) prev_huf: Option<&'a PrevHufTable>,
    pub(crate) prev_fse: &'a FseEntropy,
    /// Segment entry flags (`first_block` is per-block, not per-segment:
    /// C `isFirstBlock` is cleared after a whole block, not after an LDM
    /// segment; `dict_prefix` marks a real dictionary prefix rather than a
    /// contiguous MT overlap prefix; `attach` is the `AttachDict` path
    /// with separately built dict tables).
    pub(crate) flags: DoubleFastSegmentFlags,
    pub(crate) dict_params: Option<CParams>,
    pub(crate) dict_long_table: &'a mut Vec<u32>,
    pub(crate) dict_small_table: &'a mut Vec<u32>,
    /// Buffered `inBuff` wrap: the segment is non-contiguous, so the rep
    /// clamp low bound is `block_start` (C `dictLimit` jump).
    pub(crate) input_wrap: bool,
}
