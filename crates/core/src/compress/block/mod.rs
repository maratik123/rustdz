//! Block building: raw/RLE/compressed selection (Phase 3, subtask 3.1.4).
//!
//! A single block caps at 128 KiB regenerated size. Selection rule: RLE
//! (all bytes identical), raw (fallback), or compressed (when it beats the
//! raw encoding). Compressed blocks delegate literals encoding and sequences
//! encoding to `huffman.rs` and `sequences.rs`.

use crate::common::RepHistory;
use crate::compress::hash_table::HashTable;
use crate::compress::huffman::HuffmanTable;
use crate::compress::params::CParams;
use crate::compress::sequences::{FseEntropy, RepeatMode, demote_offcode_repeat_mode};
use crate::compress::strategy::btopt_sequences::BtOptShared;
use crate::compress::strategy::double_fast::DoubleFastShared;
use crate::compress::strategy::fast::FastState;
use crate::compress::strategy::row::FIRST_HASH_SALT;
use crate::workspace::MatchFinderScratch;
pub(crate) use dispatch::{
    BlockPipelineCtx, ColumnSegmentDispatch, RowSegmentDispatch, build_sequences,
    dispatch_column_segment, dispatch_row_segment,
};
pub(crate) use encode::{EncodeBlockCtx, encode_block};
pub(crate) use header::{
    DEFAULT_MAX_BLOCK_SIZE, MIN_PRESKIP_SIZE, RLE_MAX_LENGTH, block_header_bytes, encode_raw_block,
    encode_rle_block, max_block_size, min_gain,
};
pub(crate) use literals::{
    EncodeBodyCtx, encode_compressed_body, encode_literals_body, encode_stream_with,
    write_raw_literals,
};
pub(crate) use superblock::{TargetCblockCtx, TargetCblockFlags, target_cblock_encode_block};

pub(crate) mod dispatch;
pub(crate) mod encode;
pub(crate) mod header;
pub(crate) mod literals;
pub(crate) mod match_finding;
pub(crate) mod superblock;

/// Previous-block Huffman table retained across blocks of a frame. Mirrors the
/// C reference's `nextHuf`/`prevHuf` pair: checked tables (fresh table built in
/// an earlier block) are re-validated against the current histogram before reuse
/// (`Check`), and tables known-valid are reused directly (`Valid`).
#[derive(Debug, Clone)]
pub(crate) struct PrevHufTable {
    pub(crate) table: HuffmanTable,
    pub(crate) repeat_mode: RepeatMode,
}

/// Carry a freshly built Huffman table and the next FSE state into `shared`
/// after a confirmed block, demoting the carried offcode (`Valid -> Check`).
/// `fresh_repeat_mode` applies only when `fresh_table` is present.
/// Callers keep the RLE/raw/minGain decisions; this only confirms state.
pub(crate) fn confirm_entropy_state(
    shared: &mut FrameShared,
    fresh_table: Option<HuffmanTable>,
    fresh_repeat_mode: RepeatMode,
    next_fse: Option<FseEntropy>,
) {
    if let Some(table) = fresh_table {
        shared.prev_huf = Some(PrevHufTable {
            table,
            repeat_mode: fresh_repeat_mode,
        });
    }
    if let Some(next) = next_fse {
        shared.fse = next;
        demote_offcode_repeat_mode(&mut shared.fse);
    }
}

/// Outcome of a literals-only section encoding: the section header is appended
/// to `out` together with the content (tree header + stream, raw bytes, or an
/// RLE marker) and the sequences section.
#[derive(Debug)]
pub(crate) struct EncodedLiteralSection {
    /// Bytes appended to `out` (header + content + sequences).
    pub(crate) size: usize,
    /// Fresh Huffman table to retain for the next block (`Check` mode), if one
    /// was built. Reused tables (`hType=3`) and RLE/raw sections carry none.
    pub(crate) fresh_table: Option<HuffmanTable>,
    /// Updated FSE entropy state to retain for the next block (`nextCBlock`
    /// mirror). `Some` whenever the sequence section was built, including raw/RLE
    /// literals sections (C propagates entropy even when literals fall back to raw).
    pub(crate) next_fse: Option<FseEntropy>,
    /// Sequences section declined by the `last_count_size` guard
    /// (`lastCountSize + bitstreamSize < 4`): C returns 0 and the caller
    /// emits a raw block without confirming entropy tables.
    pub(crate) declined: bool,
}

/// Dictionary mode for a frame: no `CDict` path, a separate `CDict` finder
/// attached (`ZSTD_resetCCtx_byAttachingCDict`), or a `CDict` copied into
/// the context (`ZSTD_resetCCtx_byCopyingCDict`). The attach and copy paths
/// are mutually exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DictMode {
    /// No `CDict` path.
    None,
    /// `AttachDict` path: separate `CDict` finder for the dictionary.
    Attach,
    /// `CDict` copied into the `CCtx`.
    Copy,
}

/// Dictionary-related flags for `FrameShared`: prefix handling, the
/// `CDict`-derived row decision, and LDM dictionary seeding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct DictFlags {
    /// Prefix is a real dictionary (first job), not a contiguous MT overlap
    /// prefix: C's `dictLimit` then points at the first content position.
    pub(crate) dict_prefix: bool,
    /// Row/chain decision from the `CDict` parameters (attach/copy only).
    pub(crate) dict_row_matchfinder: bool,
    /// Fill the LDM hash table with the dictionary prefix (`seed_prefix`):
    /// Raw dictionaries only (see `ResolvedFrame::fill_ldm_dict`).
    pub(crate) fill_ldm_dict: bool,
}

/// Frame-level match-finding state. Mirrors the C reference's `matchState`,
/// which persists across blocks of a frame so matches may point back into a
/// previous block within the window.
pub(crate) struct FrameShared {
    /// Matchfinder-owned tables, literals, sequences and scratch buffers.
    pub(crate) matcher: MatchFinderScratch,
    /// External per-job LDM sequence store (MT path): when set, LDM generation
    /// is skipped inside btopt/btultra2 and this store is consumed instead.
    pub(crate) fallback_table: Option<HashTable>,
    pub(crate) prev_huf: Option<PrevHufTable>,
    /// Previous-block FSE entropy state (mirrors C `nextCBlock`/`prevCBlock`).
    pub(crate) fse: FseEntropy,
    /// Previous-block repcodes (mirrors C `nextCBlock`/`prevCBlock` rep).
    pub(crate) prev_rep: RepHistory,
    pub(crate) prefix_len: usize,
    pub(crate) btopt: Option<BtOptShared>,
    /// Dictionary mode (attach/copy are mutually exclusive).
    pub(crate) dict_mode: DictMode,
    /// `CDict` parameters for the dict finder (attachDict only).
    pub(crate) dict_params: Option<CParams>,
    /// Dictionary-related flags grouped to keep the parent's bool count low.
    pub(crate) dict_flags: DictFlags,

    /// Explicit LDM override (`None` = internal default heuristic).
    pub(crate) enable_ldm: Option<bool>,
    /// Wrapper-owned rep history for the non-opt LDM path (persisted across blocks).
    pub(crate) ldm_rep: RepHistory,
    /// Wrapper-owned next-table-update position for the non-opt LDM path.
    pub(crate) ldm_next_to_update: usize,
    /// Wrapper-owned rep history for the plain row matchfinder (persisted across blocks;
    /// mirrors C `nextCBlock->rep`).
    pub(crate) row_rep: RepHistory,
    /// Wrapper-owned next-table-update position for the plain row matchfinder
    /// (persisted across blocks; mirrors C `matchState.nextToUpdate`).
    pub(crate) row_next_to_update: usize,
    /// Row matchfinder hash salt (persisted across blocks; mirrors C
    /// `matchState.hashSalt`, constant within a job — C advances it only
    /// on a `CCtx` reset, so a fresh job starts at `FIRST_HASH_SALT`).
    pub(crate) row_hash_salt: u64,
    /// Row matchfinder accumulated hash-salt entropy (persisted across
    /// blocks; mirrors C `matchState.hashSaltEntropy`).
    pub(crate) row_hash_salt_entropy: u32,
    /// Wrapper-owned rep history for the plain column matchfinder
    /// (persisted across blocks; mirrors C `nextCBlock->rep`).
    pub(crate) column_rep: RepHistory,
    /// Wrapper-owned next-table-update position for the plain column
    /// matchfinder (persisted across blocks; mirrors C `matchState.nextToUpdate`).
    pub(crate) column_next_to_update: usize,
    /// Flags-only fast/dfast state (tables live in `matcher`).
    pub(crate) fast: FastState,
    pub(crate) dfast: DoubleFastShared,
    /// Explicit LDM parameter overrides (`None` = derived from `CParams`).
    pub(crate) ldm_overrides: crate::compress::ldm::LdmOverrides,
    /// Persistent LDM hash state for the single-thread non-opt path (one
    /// `LdState` per job, mirroring C `zc->ldmState`; lazily created on the
    /// first LDM block of a job).
    pub(crate) ldm_state: Option<crate::compress::ldm::LdState>,
    /// Buffered `inBuff` wrap for the current block (incremental path only):
    /// the segment is non-contiguous, so rep clamps use low bound
    /// `block_start` (C `dictLimit` jump after `ZSTD_window_update`).
    pub(crate) in_buff_wrap: bool,
}

impl Default for FrameShared {
    fn default() -> Self {
        Self {
            matcher: MatchFinderScratch::default(),
            fallback_table: None,
            prev_huf: None,
            fse: FseEntropy::default(),
            prev_rep: RepHistory::zero(),
            prefix_len: 0,
            btopt: None,
            dict_mode: DictMode::None,
            dict_params: None,
            dict_flags: DictFlags::default(),
            enable_ldm: None,
            ldm_rep: RepHistory::zero(),
            ldm_next_to_update: 0,
            row_rep: RepHistory::zero(),
            row_next_to_update: 0,
            row_hash_salt: FIRST_HASH_SALT,
            row_hash_salt_entropy: 0,
            column_rep: RepHistory::zero(),
            column_next_to_update: 0,
            fast: FastState::default(),
            dfast: DoubleFastShared::default(),
            ldm_overrides: crate::compress::ldm::LdmOverrides::default(),
            ldm_state: None,
            in_buff_wrap: false,
        }
    }
}

#[cfg(test)]
mod tests;
